import React, { useState } from "react";
import { jarvisClient } from "../lib/client";
import type { CorrelationTrace, RunRecord } from "../types/jarvis";

interface TraceGraphProps {
  traces: CorrelationTrace[];
  replayingRunId: string | null;
  onReplayRun: (runId: string) => Promise<void>;
  onOpenThread: (threadId: string) => void;
}

export const TraceGraph: React.FC<TraceGraphProps> = ({
  traces,
  replayingRunId,
  onReplayRun,
  onOpenThread,
}) => {
  const [selectedCorrelationId, setSelectedCorrelationId] = useState<string | null>(null);
  const [exportingRunId, setExportingRunId] = useState<string | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);
  const activeTrace =
    traces.find((t) => t.correlation_id === selectedCorrelationId) ?? traces[0] ?? null;
  const primaryRun = activeTrace?.runs[0] ?? null;

  const handleExportAuditBundle = async (runId: string) => {
    setExportingRunId(runId);
    setExportError(null);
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
      setExportError(
        err instanceof Error ? err.message : "Failed to export audit bundle."
      );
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
      <div className="view-header">
        <div>
          <h2>Workflow Trace & Multi-Agent Chaining</h2>
          <p className="muted">
            Inspect correlated runs across event-bus hops (max 3 hops) and replay any run in safe dry-run mode.
          </p>
        </div>
      </div>

      {traces.length === 0 ? (
        <div className="empty-state-box">
          No workflow traces yet. Run any agent or trigger a chained bus event to inspect its execution DAG.
        </div>
      ) : (
        <div className="trace-layout">
          <div className="trace-list">
            <div className="section-label">CORRELATION TRACES ({traces.length})</div>
            {traces.map((trace) => {
              const root = trace.runs[0];
              const isSelected = activeTrace?.correlation_id === trace.correlation_id;
              return (
                <button
                  key={trace.correlation_id}
                  type="button"
                  className={`trace-list-item ${isSelected ? "active" : ""}`}
                  onClick={() => {
                    setSelectedCorrelationId(trace.correlation_id);
                    setExportError(null);
                  }}
                >
                  <div className="trace-item-top">
                    <span className="agent-name">{root?.agent_id ?? "unknown"}</span>
                    <span className={`status-text status-text-${root?.status ?? "completed"}`}>
                      {root?.status ?? "completed"}
                    </span>
                  </div>
                  <div className="meta-line">
                    <span>{trace.run_count} run{trace.run_count === 1 ? "" : "s"}</span>
                    <span>·</span>
                    <span>{trace.max_hop} hop{trace.max_hop === 1 ? "" : "s"}</span>
                    <span>·</span>
                    <span>{new Date(trace.started_at).toLocaleTimeString()}</span>
                  </div>
                </button>
              );
            })}
          </div>

          {activeTrace && (
            <div className="trace-detail">
              <div className="trace-detail-header">
                <div>
                  <div className="section-label">CORRELATION DAG</div>
                  <div className="mono-id">{activeTrace.correlation_id}</div>
                </div>
                <div className="btn-row" style={{ alignItems: "center" }}>
                  <div className="meta-line">
                    <span>{activeTrace.run_count} node{activeTrace.run_count === 1 ? "" : "s"}</span>
                    <span>·</span>
                    <span>{activeTrace.events.length} bus events</span>
                  </div>
                  {primaryRun && (
                    <button
                      type="button"
                      className="btn-secondary btn-xs-pad"
                      disabled={exportingRunId === primaryRun.id}
                      onClick={() => void handleExportAuditBundle(primaryRun.id)}
                    >
                      {exportingRunId === primaryRun.id ? "Exporting..." : "Export Audit Bundle"}
                    </button>
                  )}
                </div>
              </div>
              {exportError && <div className="error-inline">{exportError}</div>}

              <div className="dag-columns">
                {groupByHop(activeTrace.runs).map(([hop, hopRuns], idx) => (
                  <React.Fragment key={hop}>
                    {idx > 0 && <div className="dag-arrow" aria-hidden="true">→</div>}
                    <div className="dag-column">
                      <div className="section-label">HOP {hop}</div>
                      {hopRuns.map((run) => (
                        <div key={run.id} className="dag-node">
                          <div className="dag-node-head">
                            <strong>{run.agent_id}</strong>
                            <span className={`status-text status-text-${run.status}`}>
                              {run.status}
                            </span>
                          </div>
                          <div className="meta-line">
                            <span>{run.trigger_source}</span>
                            <span>·</span>
                            <span>{run.steps_taken} steps</span>
                            {typeof run.duration_ms === "number" && (
                              <>
                                <span>·</span>
                                <span>{(run.duration_ms / 1000).toFixed(1)}s</span>
                              </>
                            )}
                            {run.dry_run && (
                              <>
                                <span>·</span>
                                <span>dry run</span>
                              </>
                            )}
                          </div>
                          {run.error && <div className="error-inline">{run.error}</div>}
                          <div className="btn-row">
                            <button
                              type="button"
                              className="btn-ghost"
                              onClick={() => onOpenThread(run.thread_id)}
                            >
                              Open Thread
                            </button>
                            <button
                              type="button"
                              className="btn-secondary"
                              disabled={replayingRunId === run.id}
                              onClick={() => onReplayRun(run.id)}
                            >
                              {replayingRunId === run.id ? "Replaying..." : "Replay (Dry Run)"}
                            </button>
                            <button
                              type="button"
                              className="btn-ghost"
                              disabled={exportingRunId === run.id}
                              onClick={() => void handleExportAuditBundle(run.id)}
                            >
                              {exportingRunId === run.id ? "Exporting..." : "Export Audit Bundle"}
                            </button>
                          </div>
                        </div>
                      ))}
                    </div>
                  </React.Fragment>
                ))}
              </div>

              <div className="trace-events-block">
                <div className="section-label">TIMELINE EVENTS ({activeTrace.events.length})</div>
                <div className="timeline-list">
                  {activeTrace.events.map((evt) => (
                    <div key={evt.id} className="timeline-row">
                      <span className="event-topic">{evt.topic}</span>
                      <span className="muted">{evt.kind}</span>
                      <span className="muted">hop {evt.correlation.hop_count}</span>
                      <span className="muted">
                        {new Date(evt.created_at).toLocaleTimeString()}
                      </span>
                    </div>
                  ))}
                </div>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
};
