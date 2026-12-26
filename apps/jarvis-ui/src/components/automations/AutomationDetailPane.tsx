import React from "react";
import type {
  AutomationRecord,
  AutomationRunSummary,
  BusEvent,
  EventRecipesResponse,
  TriggerSpec,
} from "../../types/jarvis";
import { MarkdownBody } from "../MarkdownBody";
import {
  concreteTestTopic,
  extractEventSummary,
  extractInboxSource,
  formatCountdown,
  formatDateTime,
  formatDurationMs,
  formatEventPayloadJson,
  formatRelativeAgo,
  primaryScheduleSummary,
  resolveWebhookUrl,
  statusPillMeta,
} from "./scheduleHelpers";
import type { DetailTab } from "./types";

export interface AutomationDetailPaneProps {
  selected: AutomationRecord | null;
  selectedRuns: AutomationRunSummary[];
  selectedReactiveAgentId: string | null;
  detailTab: DetailTab;
  eventRecipes: EventRecipesResponse | null;
  matchedEvents: BusEvent[];
  loadingMatchedEvents: boolean;
  expandedEventId: string | null;
  nowMs: number;
  testingEventTopic: string | null;
  runningId: string | null;
  archivingId: string | null;
  confirmDeleteId: string | null;
  deletingId: string | null;
  replayingRunId: string | null;
  exportingAuditRunId: string | null;
  onDetailTabChange: (tab: DetailTab) => void;
  onToggleExpandedEvent: (eventId: string) => void;
  onRefreshMatchedEvents: (agentId: string) => Promise<void>;
  onSendTestEvent: (topic: string) => Promise<void>;
  onCopyText: (text: string, title: string, detail?: string) => Promise<void>;
  onRunNow: (auto: AutomationRecord, dryRun: boolean) => Promise<void>;
  onOpenEditModal: (auto: AutomationRecord) => void;
  onRestore: (auto: AutomationRecord) => void;
  onArchive: (auto: AutomationRecord, archived: boolean) => Promise<void>;
  onOpenInStudio: (agentId: string) => void;
  onConfirmDeleteChange: (id: string | null) => void;
  onDelete: (auto: AutomationRecord) => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onDryRunReplay: (runId: string, automationName: string) => Promise<void>;
  onExportAuditJson: (runId: string) => Promise<void>;
}

export const AutomationDetailPane: React.FC<AutomationDetailPaneProps> = ({
  selected,
  selectedRuns,
  selectedReactiveAgentId,
  detailTab,
  eventRecipes,
  matchedEvents,
  loadingMatchedEvents,
  expandedEventId,
  nowMs,
  testingEventTopic,
  runningId,
  archivingId,
  confirmDeleteId,
  deletingId,
  replayingRunId,
  exportingAuditRunId,
  onDetailTabChange,
  onToggleExpandedEvent,
  onRefreshMatchedEvents,
  onSendTestEvent,
  onCopyText,
  onRunNow,
  onOpenEditModal,
  onRestore,
  onArchive,
  onOpenInStudio,
  onConfirmDeleteChange,
  onDelete,
  onOpenThread,
  onDryRunReplay,
  onExportAuditJson,
}) => {
  return (
    <div className="automations-detail-pane">
      {!selected ? (
        <div className="automations-empty">
          <p className="muted">
            Select an automation on the left to inspect its run history, schedule, and instructions.
          </p>
        </div>
      ) : (
        <div className="automation-detail">
          <div className="automation-detail-header">
            <div>
              <div className="automation-detail-title-row">
                <h3>{selected.name}</h3>
                <span
                  className={`auto-status-pill tone-${selected.enabled && !selected.archived ? "ok" : "idle"}`}
                >
                  {selected.archived ? "Archived" : selected.enabled ? "Active" : "Paused"}
                </span>
              </div>
              <p className="muted" style={{ margin: "4px 0 0" }}>
                {selected.description || "No description provided."}
              </p>
            </div>

            <div className="automation-detail-actions">
              {(() => {
                const eventTrig = selected.triggers.find(
                  (t): t is { type: "event"; topic: string } => t.type === "event"
                );
                if (!eventTrig) return null;
                const inboxSrc = extractInboxSource(eventTrig.topic);
                return (
                  <>
                    <button
                      type="button"
                      className="btn-secondary"
                      disabled={testingEventTopic === eventTrig.topic}
                      title={`Publish a test event to ${concreteTestTopic(eventTrig.topic)}`}
                      onClick={() => void onSendTestEvent(eventTrig.topic)}
                    >
                      {testingEventTopic === eventTrig.topic ? "Sending..." : "Test Event"}
                    </button>
                    {inboxSrc && (
                      <button
                        type="button"
                        className="btn-ghost"
                        title={`Copy POST ${resolveWebhookUrl(inboxSrc, eventRecipes)}`}
                        onClick={() => {
                          const url = resolveWebhookUrl(inboxSrc, eventRecipes);
                          void onCopyText(url, "Copied Webhook URL", url);
                        }}
                      >
                        Copy Webhook URL
                      </button>
                    )}
                  </>
                );
              })()}
              <button
                type="button"
                className="btn-primary"
                disabled={runningId === selected.id}
                onClick={() => onRunNow(selected, false)}
              >
                {runningId === selected.id ? "Starting..." : "Run Now"}
              </button>
              <button
                type="button"
                className="btn-secondary"
                disabled={runningId === selected.id}
                onClick={() => onRunNow(selected, true)}
              >
                Dry Run
              </button>
              <button
                type="button"
                className="btn-secondary"
                onClick={() => onOpenEditModal(selected)}
              >
                Edit
              </button>
              {selected.archived ? (
                <button
                  type="button"
                  className="btn-secondary"
                  disabled={archivingId === selected.id}
                  onClick={() => onRestore(selected)}
                >
                  Restore
                </button>
              ) : (
                <button
                  type="button"
                  className="btn-ghost"
                  title="Move to Archived (keeps run history)"
                  disabled={archivingId === selected.id}
                  onClick={() => void onArchive(selected, true)}
                >
                  Archive
                </button>
              )}
              <button
                type="button"
                className="btn-ghost"
                title="Inspect raw AGENT.md in Studio"
                onClick={() => onOpenInStudio(selected.id)}
              >
                AGENT.md
              </button>
              {confirmDeleteId === selected.id ? (
                <>
                  <button
                    type="button"
                    className="btn-danger-ghost"
                    disabled={deletingId === selected.id}
                    onClick={() => onDelete(selected)}
                  >
                    {deletingId === selected.id ? "Deleting..." : "Confirm Delete"}
                  </button>
                  <button
                    type="button"
                    className="btn-ghost"
                    onClick={() => onConfirmDeleteChange(null)}
                  >
                    Cancel
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  className="btn-danger-ghost"
                  onClick={() => onConfirmDeleteChange(selected.id)}
                >
                  Delete
                </button>
              )}
            </div>
          </div>

          {selectedReactiveAgentId && (
            <div className="auto-matched-events-panel">
              <div className="auto-matched-events-head">
                <div className="auto-matched-events-title">
                  <h4>Recent Matched Events ({matchedEvents.length})</h4>
                </div>
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  disabled={loadingMatchedEvents}
                  onClick={() => void onRefreshMatchedEvents(selectedReactiveAgentId)}
                >
                  {loadingMatchedEvents ? "Refreshing..." : "Refresh"}
                </button>
              </div>

              {matchedEvents.length === 0 ? (
                <p className="auto-matched-events-empty muted">
                  {loadingMatchedEvents
                    ? "Loading recent matched events..."
                    : "No matching events received yet — send a Test Event above or trigger your webhook / watch folder."}
                </p>
              ) : (
                <div className="auto-matched-events-list">
                  {matchedEvents.map((ev) => {
                    const isExpanded = expandedEventId === ev.id;
                    const summary = extractEventSummary(ev.payload);
                    return (
                      <div
                        key={ev.id}
                        className={`auto-matched-event-row ${isExpanded ? "expanded" : ""}`}
                      >
                        <button
                          type="button"
                          className="auto-matched-event-toggle"
                          aria-expanded={isExpanded}
                          onClick={() => onToggleExpandedEvent(ev.id)}
                        >
                          <span className="auto-matched-event-chevron" aria-hidden="true">
                            {isExpanded ? "▾" : "▸"}
                          </span>
                          <span className="auto-matched-event-topic" title={ev.topic}>
                            {ev.topic}
                          </span>
                          <span
                            className="auto-matched-event-summary"
                            title={summary ?? undefined}
                          >
                            {summary ?? "Click to inspect payload"}
                          </span>
                          <span
                            className="auto-matched-event-time"
                            title={formatDateTime(ev.created_at)}
                          >
                            {formatRelativeAgo(ev.created_at, nowMs)}
                          </span>
                        </button>
                        {isExpanded && (
                          <pre className="auto-matched-event-payload">
                            {formatEventPayloadJson(ev.payload)}
                          </pre>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}

          <div
            className="automation-detail-tabs"
            role="tablist"
            aria-label="Automation detail sections"
          >
            <button
              type="button"
              role="tab"
              aria-selected={detailTab === "history"}
              className={`automation-detail-tab ${detailTab === "history" ? "active" : ""}`}
              onClick={() => onDetailTabChange("history")}
            >
              <span>Run History</span>
              <span className="auto-detail-tab-count">{selected.total_runs}</span>
              {selected.failed_runs > 0 && (
                <span className="auto-detail-tab-err">
                  {selected.failed_runs} failed
                </span>
              )}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={detailTab === "overview"}
              className={`automation-detail-tab ${detailTab === "overview" ? "active" : ""}`}
              onClick={() => onDetailTabChange("overview")}
            >
              <span>Overview &amp; Runbook</span>
            </button>
          </div>

          {detailTab === "history" ? (
            <div className="automation-section">
              <div className="automation-section-head">
                <h4>Recent Runs ({selected.total_runs})</h4>
                <span className="muted">
                  Click any run to inspect its dedicated thread
                </span>
              </div>
              {selectedRuns.length === 0 ? (
                <div className="automation-empty-inline automation-empty-inline-row">
                  <span>
                    No runs yet. Click <strong>Run Now</strong> to execute this automation
                    in a fresh thread.
                  </span>
                  <button
                    type="button"
                    className="btn-primary btn-xs"
                    disabled={runningId === selected.id}
                    onClick={() => onRunNow(selected, false)}
                  >
                    {runningId === selected.id ? "Starting..." : "Run Now"}
                  </button>
                </div>
              ) : (
                <div className="automation-runs-list">
                  {selectedRuns.map((run) => {
                    const pill = statusPillMeta(run.status);
                    const isReplaying = replayingRunId === run.id;
                    const isExporting = exportingAuditRunId === run.id;
                    return (
                      <div
                        key={run.id}
                        role="button"
                        tabIndex={0}
                        className="automation-run-row auto-run-row-clickable"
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
                        <div className="automation-run-main">
                          <span className={`auto-status-pill tone-${pill.tone}`}>
                            <span className={`auto-status-dot tone-${pill.tone}`} />
                            <span>{pill.label}</span>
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
                              void onDryRunReplay(run.id, selected.name);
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
                        {run.error && (
                          <div className="automation-run-error">{run.error}</div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          ) : (
            <div className="automation-detail-overview">
              <div className="automation-meta-grid">
                <div className="automation-meta-cell">
                  <span className="field-label">Schedule</span>
                  <div className="automation-meta-val">
                    {primaryScheduleSummary(selected.triggers)}
                  </div>
                  <div className="muted auto-meta-sub">
                    {(() => {
                      const watchTrig = selected.triggers.find(
                        (t): t is Extract<TriggerSpec, { type: "watch-folder" }> =>
                          t.type === "watch-folder"
                      );
                      const eventTrig = selected.triggers.find(
                        (t): t is { type: "event"; topic: string } => t.type === "event"
                      );
                      if (!selected.enabled) return "Paused — toggle switch to resume";
                      if (selected.next_run_at) {
                        return `Next run: ${formatDateTime(selected.next_run_at)} (${formatCountdown(selected.next_run_at, nowMs)})`;
                      }
                      if (watchTrig) {
                        return `Watching ${watchTrig.path} (${watchTrig.debounce_secs ?? 5}s debounce)`;
                      }
                      if (eventTrig) {
                        const inboxSrc = extractInboxSource(eventTrig.topic);
                        return inboxSrc
                          ? `Webhook POST ${resolveWebhookUrl(inboxSrc, eventRecipes)}`
                          : `Listening on topic ${eventTrig.topic}`;
                      }
                      return "Triggered manually or by event";
                    })()}
                  </div>
                </div>

                <div className="automation-meta-cell">
                  <span className="field-label">Thread Behavior</span>
                  <div className="automation-meta-val">
                    {selected.fresh_thread_per_run
                      ? "Fresh thread per run"
                      : "Shared default thread"}
                  </div>
                  <div className="muted auto-meta-sub">
                    Mode: {selected.agent_mode} · Permissions: {selected.permission_mode}
                  </div>
                </div>

                <div className="automation-meta-cell">
                  <span className="field-label">Working Directory</span>
                  <div
                    className="automation-meta-val truncate"
                    title={selected.working_directory ?? "Daemon default"}
                  >
                    {selected.working_directory || "Daemon default workspace"}
                  </div>
                  <div className="muted auto-meta-sub">
                    Model: {selected.model || "Active default"} · Max steps:{" "}
                    {selected.max_steps}
                  </div>
                </div>

                <div className="automation-meta-cell">
                  <span className="field-label">MCP Servers</span>
                  <div className="automation-meta-val">
                    {selected.mcp_servers.length > 0
                      ? selected.mcp_servers.join(", ")
                      : "None"}
                  </div>
                  <div className="muted auto-meta-sub">
                    File: ./agents/{selected.id}/AGENT.md
                  </div>
                </div>
              </div>

              <div className="automation-section">
                <div className="automation-section-head">
                  <h4>Instructions / Runbook</h4>
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => onOpenEditModal(selected)}
                  >
                    Edit Instructions
                  </button>
                </div>
                <div className="automation-instructions-box">
                  <MarkdownBody
                    content={selected.instructions || "_No instructions set._"}
                  />
                </div>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
};
