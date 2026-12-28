import React, { useMemo, useState } from "react";
import type { BusEvent, RunRecord } from "../types/jarvis";

interface EventStreamProps {
  events: BusEvent[];
  runs: RunRecord[];
  activeThreadId: string | null;
  activeAgentId?: string | null;
  linkedThreadIds?: string[];
  onReplayRun?: (runId: string) => void;
}

export const EventStream: React.FC<EventStreamProps> = ({
  events,
  runs,
  activeThreadId,
  linkedThreadIds = [],
  onReplayRun,
}) => {
  const [scope, setScope] = useState<"active" | "all">("active");

  const threadScopeSet = useMemo(() => {
    const set = new Set<string>();
    if (activeThreadId) set.add(activeThreadId);
    for (const id of linkedThreadIds) {
      if (id) set.add(id);
    }
    return set;
  }, [activeThreadId, linkedThreadIds]);

  const filteredRuns = useMemo(() => {
    if (scope !== "active" || threadScopeSet.size === 0) return runs;
    return runs.filter((r) => Boolean(r.thread_id && threadScopeSet.has(r.thread_id)));
  }, [runs, scope, threadScopeSet]);

  const filteredEvents = useMemo(() => {
    if (scope !== "active" || threadScopeSet.size === 0) return events;
    return events.filter((e) => Boolean(e.thread_id && threadScopeSet.has(e.thread_id)));
  }, [events, scope, threadScopeSet]);

  return (
    <section className="panel-section grow">
      <div className="inspector-scope-row">
        <div className="section-label" style={{ marginBottom: 0 }}>
          TELEMETRY
        </div>
        <div className="segmented-mini" role="group" aria-label="Telemetry scope">
          <button
            type="button"
            className={`seg-btn ${scope === "active" ? "active" : ""}`}
            onClick={() => setScope("active")}
          >
            This Thread
          </button>
          <button
            type="button"
            className={`seg-btn ${scope === "all" ? "active" : ""}`}
            onClick={() => setScope("all")}
          >
            All ({events.length})
          </button>
        </div>
      </div>

      <div className="section-label" style={{ marginTop: 10 }}>
        RUNS ({filteredRuns.length})
      </div>
      <div className="run-list">
        {filteredRuns.slice(0, 6).map((r) => (
          <div key={r.id} className="run-row">
            <div className="run-row-info">
              <div className="run-row-top">
                <span className="run-agent">{r.agent_id}</span>
                <span className={`status-text status-text-${r.status}`}>{r.status}</span>
              </div>
              <div className="muted">
                {r.trigger_source} · {r.steps_taken} steps
                {typeof r.hop_count === "number" && r.hop_count > 0 ? ` · hop ${r.hop_count}` : ""}
                {r.dry_run ? " · dry" : ""}
              </div>
            </div>
            {onReplayRun && (
              <button
                type="button"
                className="btn-ghost btn-xs"
                title="Replay this run in dry-run mode"
                onClick={() => onReplayRun(r.id)}
              >
                Replay
              </button>
            )}
          </div>
        ))}
        {filteredRuns.length === 0 && (
          <div className="empty-hint">
            {scope === "active" ? "No runs in this thread yet." : "No runs yet."}
          </div>
        )}
      </div>

      <div className="section-label" style={{ marginTop: 14 }}>
        LIVE EVENT BUS ({filteredEvents.length})
      </div>
      <div className="event-list">
        {filteredEvents.slice(0, 30).map((evt) => (
          <div key={evt.id} className="event-row">
            <div className="event-top">
              <span className="event-topic">{evt.topic}</span>
              <span className="muted">hop {evt.correlation.hop_count}</span>
            </div>
            <div className="event-sub">
              <span>{evt.kind}</span>
              <span>{new Date(evt.created_at).toLocaleTimeString()}</span>
            </div>
          </div>
        ))}
        {filteredEvents.length === 0 && (
          <div className="empty-hint">No events in this thread yet.</div>
        )}
      </div>
    </section>
  );
};
