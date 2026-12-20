import React, { useMemo, useState } from "react";
import { jarvisClient } from "../lib/client";
import {
  formatCompactNumber,
  formatExactTokens,
  formatTokens,
  getCacheHitPercent,
  getCreditBadgeText,
} from "../lib/usage";
import type { CorrelationTrace, RunRecord } from "../types/jarvis";

interface TraceGraphProps {
  traces: CorrelationTrace[];
  replayingRunId: string | null;
  onReplayRun: (runId: string) => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onRefresh?: () => Promise<void>;
}

function formatDuration(ms?: number | null): string | null {
  if (typeof ms !== "number" || Number.isNaN(ms)) return null;
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function formatTraceTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  const now = new Date();
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  return sameDay
    ? d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })
    : d.toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

export const TraceGraph: React.FC<TraceGraphProps> = ({
  traces,
  replayingRunId,
  onReplayRun,
  onOpenThread,
  onRefresh,
}) => {
  const [selectedCorrelationId, setSelectedCorrelationId] = useState<string | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [statusFilter, setStatusFilter] = useState<"all" | "completed" | "failed" | "running">("all");
  const [showEventOnly, setShowEventOnly] = useState(false);
  const [expandedEventIds, setExpandedEventIds] = useState<Record<string, boolean>>({});
  const [exportingRunId, setExportingRunId] = useState<string | null>(null);
  const [cleaning, setCleaning] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  const eventOnlyCount = useMemo(
    () => traces.filter((t) => !(t.has_runs ?? t.run_count > 0)).length,
    [traces]
  );

  const visibleTraces = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return traces.filter((t) => {
      const hasRuns = t.has_runs ?? t.run_count > 0;
      if (!showEventOnly && !hasRuns) return false;

      const status = (t.status ?? t.runs[0]?.status ?? "completed").toLowerCase();
      if (statusFilter === "completed" && status !== "completed") return false;
      if (statusFilter === "failed" && status !== "failed") return false;
      if (
        statusFilter === "running" &&
        !["running", "waiting_approval", "waiting_input", "waiting_auth"].includes(status)
      ) {
        return false;
      }

      if (!q) return true;
      const haystack = [
        t.title ?? "",
        t.agent_name ?? "",
        t.agent_id ?? "",
        t.correlation_id,
        ...t.runs.map((r) => `${r.agent_id} ${r.trigger_source} ${r.error ?? ""}`),
        ...t.events.map((e) => `${e.topic} ${e.kind}`),
      ]
        .join(" ")
        .toLowerCase();
      return haystack.includes(q);
    });
  }, [traces, searchQuery, statusFilter, showEventOnly]);

  const activeTrace =
    visibleTraces.find((t) => t.correlation_id === selectedCorrelationId) ??
    visibleTraces[0] ??
    null;
  const primaryRun = activeTrace?.runs[0] ?? null;

  const toggleEventExpanded = (id: string) => {
    setExpandedEventIds((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const handleCleanupOrphans = async () => {
    if (cleaning) return;
    setCleaning(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.cleanupOrphanedTraces();
      if (onRefresh) await onRefresh();
      setFeedback({
        kind: "ok",
        text:
          res.deleted_events > 0
            ? `Cleaned up ${res.deleted_events} orphaned event${res.deleted_events === 1 ? "" : "s"} from deleted threads.`
            : "No orphaned events from deleted threads found.",
      });
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof Error ? err.message : "Failed to clean up orphaned events.",
      });
    } finally {
      setCleaning(false);
    }
  };

  const handleReplay = async (runId: string) => {
    setFeedback(null);
    try {
      await onReplayRun(runId);
      setFeedback({
        kind: "ok",
        text: "Started dry-run replay in a fresh thread.",
      });
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof Error ? err.message : "Replay failed.",
      });
    }
  };

  const handleExportAuditBundle = async (runId: string) => {
    setExportingRunId(runId);
    setFeedback(null);
    try {
      const bundle = await jarvisClient.getRunAuditBundle(runId);
      const json = JSON.stringify(bundle, null, 2);
      const blob = new Blob([json], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = `jarvis-audit-${runId.slice(0, 8)}.json`;
      document.body.appendChild(link);
      link.click();
      link.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof Error ? err.message : "Failed to export audit bundle.",
      });
    } finally {
      setExportingRunId((prev) => (prev === runId ? null : prev));
    }
  };

  const groupByHop = (runs: RunRecord[]) => {
    const map = new Map<number, RunRecord[]>();
    for (const r of runs) {
      const hop = r.hop_count ?? 0;
      const list = map.get(hop) ?? [];
      list.push(r);
      map.set(hop, list);
    }
    return Array.from(map.entries()).sort((a, b) => a[0] - b[0]);
  };

  return (
    <div className="workspace-view">
      <div className="view-header view-header-row">
        <div>
          <h2>Workflow Traces &amp; Execution Audit</h2>
          <p className="muted">
            Inspect correlated agent runs, multi-hop bus chains, and expandable event payloads. Replay any run in safe dry-run mode.
          </p>
        </div>
        {eventOnlyCount > 0 && (
          <div className="btn-row">
            <button
              type="button"
              className={`btn-ghost ${showEventOnly ? "active" : ""}`}
              onClick={() => setShowEventOnly((prev) => !prev)}
            >
              {showEventOnly ? "Hide" : "Show"} System/Archived ({eventOnlyCount})
            </button>
            <button
              type="button"
              className="btn-secondary"
              disabled={cleaning}
              onClick={() => void handleCleanupOrphans()}
              title="Delete leftover bus events whose threads were already deleted"
            >
              {cleaning ? "Cleaning..." : "Clean Archived Events"}
            </button>
          </div>
        )}
      </div>

      <div className="trace-filter-bar">
        <input
          type="text"
          className="trace-search-input"
          placeholder="Search traces by thread title, agent, topic, or correlation ID..."
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
        />
        <div className="trace-status-pills" role="tablist" aria-label="Filter trace status">
          {(["all", "completed", "running", "failed"] as const).map((st) => (
            <button
              key={st}
              type="button"
              role="tab"
              aria-selected={statusFilter === st}
              className={`btn-ghost btn-xs ${statusFilter === st ? "active" : ""}`}
              onClick={() => setStatusFilter(st)}
            >
              {st === "all" ? "All" : st.charAt(0).toUpperCase() + st.slice(1)}
            </button>
          ))}
        </div>
      </div>

      {feedback && (
        <div className={`feedback-banner ${feedback.kind === "ok" ? "feedback-ok" : "feedback-err"}`}>
          {feedback.text}
        </div>
      )}

      {visibleTraces.length === 0 ? (
        <div className="empty-state-box">
          {traces.length === 0
            ? "No workflow traces yet. Run Jarvis or any automation to inspect its execution trace."
            : "No traces match the current filter."}
        </div>
      ) : (
        <div className="trace-layout">
          <div className="trace-list">
            <div className="section-label">
              TRACES ({visibleTraces.length}
              {visibleTraces.length !== traces.length ? ` of ${traces.length}` : ""})
            </div>
            {visibleTraces.map((trace) => {
              const isSelected = activeTrace?.correlation_id === trace.correlation_id;
              const status = trace.status ?? trace.runs[0]?.status ?? "completed";
              const title =
                trace.title ||
                trace.agent_name ||
                trace.runs[0]?.agent_id ||
                trace.events[0]?.agent_id ||
                trace.events[0]?.topic ||
                "System Event";
              const agentLabel = trace.agent_name || trace.agent_id || trace.runs[0]?.agent_id || "system";
              const dur = formatDuration(trace.duration_ms);
              const isEventOnly = !(trace.has_runs ?? trace.run_count > 0);
              return (
                <button
                  key={trace.correlation_id}
                  type="button"
                  className={`trace-list-item ${isSelected ? "active" : ""}`}
                  onClick={() => {
                    setSelectedCorrelationId(trace.correlation_id);
                    setFeedback(null);
                  }}
                >
                  <div className="trace-item-top">
                    <span className="agent-name truncate" title={title}>
                      {title}
                    </span>
                    <span className={`status-text status-text-${status}`}>
                      {status.replace("_", " ")}
                    </span>
                  </div>
                  <div className="meta-line">
                    <span>{agentLabel}</span>
                    {trace.dry_run && (
                      <>
                        <span>·</span>
                        <span className="kb-mini-tag">dry run</span>
                      </>
                    )}
                    {isEventOnly ? (
                      <>
                        <span>·</span>
                        <span>{trace.events.length} event{trace.events.length === 1 ? "" : "s"}</span>
                      </>
                    ) : (
                      <>
                        <span>·</span>
                        <span>{trace.run_count} run{trace.run_count === 1 ? "" : "s"}</span>
                      </>
                    )}
                    {dur && (
                      <>
                        <span>·</span>
                        <span>{dur}</span>
                      </>
                    )}
                    {trace.usage && trace.usage.calls > 0 && (
                      <>
                        <span>·</span>
                        <span className="usage-inline-stat">
                          {formatTokens(trace.usage.total_tokens)}
                          {getCreditBadgeText(trace.usage)
                            ? ` · ${getCreditBadgeText(trace.usage)}`
                            : ""}
                        </span>
                      </>
                    )}
                    <span>·</span>
                    <span>{formatTraceTime(trace.started_at)}</span>
                  </div>
                </button>
              );
            })}
          </div>

          {activeTrace && (
            <div className="trace-detail">
              <div className="trace-detail-header">
                <div style={{ minWidth: 0 }}>
                  <div className="section-label">
                    {(activeTrace.has_runs ?? activeTrace.run_count > 0)
                      ? "CORRELATION TRACE"
                      : "SYSTEM / ARCHIVED EVENT TRACE"}
                  </div>
                  <div className="trace-detail-title">
                    {activeTrace.title || activeTrace.agent_name || activeTrace.agent_id}
                  </div>
                  <div className="mono-id muted" style={{ fontSize: 11, marginTop: 2 }}>
                    {activeTrace.correlation_id}
                  </div>
                </div>
                <div className="btn-row" style={{ alignItems: "center", flexShrink: 0 }}>
                  <div className="meta-line">
                    <span>
                      {activeTrace.run_count} run{activeTrace.run_count === 1 ? "" : "s"}
                    </span>
                    <span>·</span>
                    <span>
                      {activeTrace.events.length} event{activeTrace.events.length === 1 ? "" : "s"}
                    </span>
                    {formatDuration(activeTrace.duration_ms) && (
                      <>
                        <span>·</span>
                        <span>{formatDuration(activeTrace.duration_ms)}</span>
                      </>
                    )}
                    {activeTrace.usage && activeTrace.usage.calls > 0 && (
                      <>
                        <span>·</span>
                        <span
                          className="usage-inline-pill"
                          title={`Input: ${formatExactTokens(activeTrace.usage.input_tokens)} · Output: ${formatExactTokens(activeTrace.usage.output_tokens)}${
                            activeTrace.usage.cache_read_tokens > 0
                              ? ` · Cache read: ${formatExactTokens(activeTrace.usage.cache_read_tokens)}`
                              : ""
                          }${
                            activeTrace.usage.reasoning_tokens > 0
                              ? ` · Reasoning: ${formatExactTokens(activeTrace.usage.reasoning_tokens)}`
                              : ""
                          }`}
                        >
                          {formatTokens(activeTrace.usage.total_tokens)}
                          {getCreditBadgeText(activeTrace.usage)
                            ? ` · ${getCreditBadgeText(activeTrace.usage)}`
                            : ""}
                        </span>
                      </>
                    )}
                  </div>
                  {activeTrace.thread_id && (
                    <button
                      type="button"
                      className="btn-ghost btn-xs-pad"
                      onClick={() => onOpenThread(activeTrace.thread_id!)}
                    >
                      Open Thread ↗
                    </button>
                  )}
                  {primaryRun && (
                    <button
                      type="button"
                      className="btn-secondary btn-xs-pad"
                      disabled={exportingRunId === primaryRun.id}
                      onClick={() => void handleExportAuditBundle(primaryRun.id)}
                    >
                      {exportingRunId === primaryRun.id ? "Exporting..." : "Export Audit JSON"}
                    </button>
                  )}
                </div>
              </div>

              {activeTrace.runs.length > 0 ? (
                <div className="dag-columns">
                  {groupByHop(activeTrace.runs).map(([hop, hopRuns], idx) => (
                    <React.Fragment key={hop}>
                      {idx > 0 && (
                        <div className="dag-arrow" aria-hidden="true">
                          →
                        </div>
                      )}
                      <div className="dag-column">
                        <div className="section-label">HOP {hop}</div>
                        {hopRuns.map((run) => (
                          <div key={run.id} className="dag-node">
                            <div className="dag-node-head">
                              <strong>{run.agent_id}</strong>
                              <span className={`status-text status-text-${run.status}`}>
                                {run.status.replace("_", " ")}
                              </span>
                            </div>
                            <div className="meta-line">
                              <span>{run.trigger_source}</span>
                              <span>·</span>
                              <span>
                                {run.steps_taken} step{run.steps_taken === 1 ? "" : "s"}
                              </span>
                              {formatDuration(run.duration_ms) && (
                                <>
                                  <span>·</span>
                                  <span>{formatDuration(run.duration_ms)}</span>
                                </>
                              )}
                              {run.dry_run && (
                                <>
                                  <span>·</span>
                                  <span className="kb-mini-tag">dry run</span>
                                </>
                              )}
                            </div>
                            {run.usage && run.usage.calls > 0 && (
                              <div className="trace-run-usage">
                                <span
                                  className="trace-usage-chip"
                                  title={`Total: ${formatExactTokens(run.usage.total_tokens)} tokens across ${run.usage.calls} API call${run.usage.calls === 1 ? "" : "s"}`}
                                >
                                  {formatTokens(run.usage.total_tokens)}
                                </span>
                                <span className="trace-usage-detail">
                                  {formatCompactNumber(run.usage.input_tokens)} in /{" "}
                                  {formatCompactNumber(run.usage.output_tokens)} out
                                </span>
                                {run.usage.cache_read_tokens > 0 && (
                                  <span className="trace-usage-detail">
                                    · {formatCompactNumber(run.usage.cache_read_tokens)} cached
                                    {getCacheHitPercent(run.usage) !== null
                                      ? ` (${getCacheHitPercent(run.usage)}%)`
                                      : ""}
                                  </span>
                                )}
                                {run.usage.reasoning_tokens > 0 && (
                                  <span className="trace-usage-detail">
                                    · {formatCompactNumber(run.usage.reasoning_tokens)} rsn
                                  </span>
                                )}
                                {getCreditBadgeText(run.usage) ? (
                                  <span className="trace-usage-credit-chip">
                                    {getCreditBadgeText(run.usage)}
                                  </span>
                                ) : run.usage.has_byok ? (
                                  <span className="kb-mini-tag">BYOK</span>
                                ) : null}
                              </div>
                            )}
                            {run.error && <div className="error-inline">{run.error}</div>}
                            <div className="btn-row" style={{ marginTop: 10 }}>
                              <button
                                type="button"
                                className="btn-ghost btn-xs"
                                onClick={() => onOpenThread(run.thread_id)}
                              >
                                Open Thread
                              </button>
                              <button
                                type="button"
                                className="btn-secondary btn-xs"
                                disabled={replayingRunId === run.id}
                                onClick={() => void handleReplay(run.id)}
                              >
                                {replayingRunId === run.id ? "Replaying..." : "Replay (Dry Run)"}
                              </button>
                              <button
                                type="button"
                                className="btn-ghost btn-xs"
                                disabled={exportingRunId === run.id}
                                onClick={() => void handleExportAuditBundle(run.id)}
                              >
                                {exportingRunId === run.id ? "Exporting..." : "Audit JSON"}
                              </button>
                            </div>
                          </div>
                        ))}
                      </div>
                    </React.Fragment>
                  ))}
                </div>
              ) : (
                <div className="empty-state-box">
                  This trace contains standalone bus events (for example, an approval decision or events from an archived thread) with no active run record attached.
                </div>
              )}

              <div className="trace-events-block">
                <div className="section-label">
                  TIMELINE EVENTS ({activeTrace.events.length}) — click any row to inspect payload
                </div>
                <div className="timeline-list">
                  {activeTrace.events.map((evt) => {
                    const expanded = Boolean(expandedEventIds[evt.id]);
                    return (
                      <div key={evt.id} className="timeline-item-wrap">
                        <button
                          type="button"
                          className={`timeline-row timeline-row-btn ${expanded ? "expanded" : ""}`}
                          onClick={() => toggleEventExpanded(evt.id)}
                        >
                          <span className="event-topic">
                            <span style={{ marginRight: 6, opacity: 0.6 }}>
                              {expanded ? "▾" : "▸"}
                            </span>
                            {evt.topic}
                          </span>
                          <span className="muted">{evt.kind}</span>
                          <span className="muted">
                            {evt.agent_id ? `${evt.agent_id} · ` : ""}hop {evt.correlation.hop_count}
                          </span>
                          <span className="muted">{formatTraceTime(evt.created_at)}</span>
                        </button>
                        {expanded && (
                          <pre className="timeline-payload">
                            {JSON.stringify(evt.payload, null, 2)}
                          </pre>
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
};
