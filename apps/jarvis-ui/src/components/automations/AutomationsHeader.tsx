import React from "react";
import type {
  AutomationsBanner,
  AutomationsStats,
  FilterMode,
  RunHistoryStatusFilter,
  TabCounts,
  TopViewMode,
  ViewTab,
} from "./types";

export interface AutomationsHeaderProps {
  automationsCount: number;
  totalRunsCount: number;
  stats: AutomationsStats;
  viewMode: TopViewMode;
  historyStatusFilter: RunHistoryStatusFilter;
  banner: AutomationsBanner | null;
  onCreateNew: () => void;
  onDismissBanner: () => void;
  onViewModeChange: (mode: TopViewMode) => void;
  onOpenRunHistory: (status?: RunHistoryStatusFilter, automationId?: string) => void;
}

export const AutomationsHeader: React.FC<AutomationsHeaderProps> = ({
  automationsCount,
  totalRunsCount,
  stats,
  viewMode,
  historyStatusFilter,
  banner,
  onCreateNew,
  onDismissBanner,
  onViewModeChange,
  onOpenRunHistory,
}) => {
  return (
    <>
      <div className="view-header view-header-row">
        <div>
          <h2>Automations</h2>
          <p className="muted">
            Schedule recurring workflows in the background daemon. Each run starts in a fresh thread so history stays clean and easy to inspect.
          </p>
        </div>
        <button type="button" className="btn-primary" onClick={onCreateNew}>
          + New Automation
        </button>
      </div>

      {banner && (
        <div className={`studio-feedback ${banner.kind === "err" ? "err" : "ok"}`}>
          <span>{banner.text}</span>
          <button
            type="button"
            className="btn-ghost btn-xs"
            onClick={onDismissBanner}
            aria-label="Dismiss message"
          >
            Dismiss
          </button>
        </div>
      )}

      <div className="automations-mode-bar">
        <div
          className="automations-mode-switcher"
          role="tablist"
          aria-label="Automations view mode"
        >
          <button
            type="button"
            role="tab"
            aria-selected={viewMode === "automations"}
            className={`automations-mode-tab ${viewMode === "automations" ? "active" : ""}`}
            onClick={() => onViewModeChange("automations")}
          >
            <span>Automations</span>
            <span className="auto-mode-count">{automationsCount}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={viewMode === "history"}
            className={`automations-mode-tab ${viewMode === "history" ? "active" : ""}`}
            onClick={() => onViewModeChange("history")}
          >
            <span>Run History</span>
            <span className="auto-mode-count">{totalRunsCount}</span>
            {stats.failedRuns > 0 && (
              <span
                className="auto-mode-badge-err"
                title={`${stats.failedRuns} failed ${stats.failedRuns === 1 ? "run" : "runs"}`}
              >
                {stats.failedRuns} failed
              </span>
            )}
          </button>
        </div>

        <span className="automations-mode-hint">
          {viewMode === "history"
            ? "Click any run row to jump straight into its thread"
            : "Select an automation to inspect runs, schedule, and runbook"}
        </span>
      </div>

      <div className="automations-kpi-strip">
        <div
          role="button"
          tabIndex={0}
          className={`automation-kpi automation-kpi-clickable ${
            viewMode === "automations" ? "is-active" : ""
          }`}
          onClick={() => onViewModeChange("automations")}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              onViewModeChange("automations");
            }
          }}
        >
          <span className="automation-kpi-label">Automations</span>
          <span className="automation-kpi-value">{stats.total}</span>
        </div>
        <div className="automation-kpi">
          <span className="automation-kpi-label">Active</span>
          <span className="automation-kpi-value kpi-ok">{stats.active}</span>
        </div>
        <div
          role="button"
          tabIndex={0}
          className={`automation-kpi ${stats.running > 0 ? "automation-kpi-clickable" : ""} ${
            viewMode === "history" && historyStatusFilter === "running" ? "is-active" : ""
          }`}
          onClick={() => {
            if (stats.running > 0) onOpenRunHistory("running", "all");
          }}
          onKeyDown={(e) => {
            if (stats.running > 0 && (e.key === "Enter" || e.key === " ")) {
              e.preventDefault();
              onOpenRunHistory("running", "all");
            }
          }}
        >
          <span className="automation-kpi-label">Running Now</span>
          <span className={`automation-kpi-value ${stats.running > 0 ? "kpi-live" : ""}`}>
            {stats.running}
          </span>
        </div>
        <div
          role="button"
          tabIndex={0}
          className={`automation-kpi automation-kpi-clickable ${
            viewMode === "history" && historyStatusFilter === "all" ? "is-active" : ""
          }`}
          title="View all automation run history"
          onClick={() => onOpenRunHistory("all", "all")}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              onOpenRunHistory("all", "all");
            }
          }}
        >
          <div className="automation-kpi-label-row">
            <span className="automation-kpi-label">Total Runs</span>
            <span className="automation-kpi-cue">History →</span>
          </div>
          <span className="automation-kpi-value">{totalRunsCount}</span>
        </div>
        <div
          role="button"
          tabIndex={0}
          className={`automation-kpi ${stats.failedRuns > 0 ? "automation-kpi-clickable" : ""} ${
            viewMode === "history" && historyStatusFilter === "failed" ? "is-active" : ""
          }`}
          title={stats.failedRuns > 0 ? "View failed automation runs" : undefined}
          onClick={() => {
            if (stats.failedRuns > 0) onOpenRunHistory("failed", "all");
          }}
          onKeyDown={(e) => {
            if (stats.failedRuns > 0 && (e.key === "Enter" || e.key === " ")) {
              e.preventDefault();
              onOpenRunHistory("failed", "all");
            }
          }}
        >
          <div className="automation-kpi-label-row">
            <span className="automation-kpi-label">Failed Runs</span>
            {stats.failedRuns > 0 && <span className="automation-kpi-cue">Filter →</span>}
          </div>
          <span className={`automation-kpi-value ${stats.failedRuns > 0 ? "kpi-err" : ""}`}>
            {stats.failedRuns}
          </span>
        </div>
      </div>
    </>
  );
};

export interface AutomationsFilterBarProps {
  viewTab: ViewTab;
  tabCounts: TabCounts;
  filterMode: FilterMode;
  search: string;
  onViewTabChange: (tab: ViewTab) => void;
  onFilterModeChange: (mode: FilterMode) => void;
  onSearchChange: (search: string) => void;
}

export const AutomationsFilterBar: React.FC<AutomationsFilterBarProps> = ({
  viewTab,
  tabCounts,
  filterMode,
  search,
  onViewTabChange,
  onFilterModeChange,
  onSearchChange,
}) => {
  return (
    <>
      <div
        className="automations-filter-pills auto-view-tabs"
        role="tablist"
        aria-label="Automation views"
      >
        {(
          [
            ["active", "Active", tabCounts.active],
            ["onetime", "One-Time", tabCounts.onetime],
            ["archived", "Archived", tabCounts.archived],
          ] as Array<[ViewTab, string, number]>
        ).map(([key, label, count]) => (
          <button
            key={key}
            type="button"
            role="tab"
            aria-selected={viewTab === key}
            className={`auto-filter-pill ${viewTab === key ? "active" : ""}`}
            onClick={() => onViewTabChange(key)}
          >
            <span>{label}</span>
            <span className="auto-pill-count">{count}</span>
          </button>
        ))}
      </div>

      <div className="automations-toolbar">
        <div className="automations-filter-pills" role="tablist" aria-label="Filter automations">
          {(
            [
              ["all", "All"],
              ["active", "Enabled"],
              ["paused", "Paused"],
              ["scheduled", "Scheduled"],
              ["event", "Event-Driven"],
              ["manual", "Manual"],
            ] as Array<[FilterMode, string]>
          ).map(([key, label]) => (
            <button
              key={key}
              type="button"
              className={`auto-filter-pill ${filterMode === key ? "active" : ""}`}
              onClick={() => onFilterModeChange(key)}
            >
              {label}
            </button>
          ))}
        </div>
        <input
          type="text"
          className="automations-search"
          placeholder="Search automations or schedules..."
          value={search}
          onChange={(e) => onSearchChange(e.target.value)}
          aria-label="Search automations"
        />
      </div>
    </>
  );
};
