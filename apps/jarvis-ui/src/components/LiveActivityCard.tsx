import React, { useEffect, useMemo, useState } from "react";
import type { A2ATaskRecord, A2ATaskState, BusEvent, RunRecord } from "../types/jarvis";

interface LiveActivityCardProps {
  activeRun: RunRecord;
  agentTitle: string;
  tasks: A2ATaskRecord[];
  threadEvents: BusEvent[];
  reasoningText?: string | null;
  cancelling: boolean;
  onCancel: (runId: string) => void;
  onOpenThread?: (threadId: string) => void;
}

function formatStateLabel(state: A2ATaskState): string {
  switch (state) {
    case "submitted":
      return "queued";
    case "working":
      return "working";
    case "input-required":
      return "approval required";
    case "completed":
      return "completed";
    case "canceled":
      return "stopped";
    case "failed":
      return "failed";
  }
}

function formatElapsed(ms: number): string {
  const totalSec = ms / 1000;
  if (totalSec < 60) {
    return `${totalSec.toFixed(1)}s`;
  }
  const mins = Math.floor(totalSec / 60);
  const secs = Math.floor(totalSec % 60);
  return `${mins}m ${secs.toString().padStart(2, "0")}s`;
}

const StepStatusIcon: React.FC<{ status: "running" | "ok" | "err" | "waiting" }> = ({
  status,
}) => {
  if (status === "ok") {
    return (
      <svg
        width="12"
        height="12"
        viewBox="0 0 16 16"
        fill="none"
        aria-hidden="true"
        className="a2a-step-glyph"
      >
        <path
          d="M3.5 8.5L6.5 11.5L12.5 4.75"
          stroke="currentColor"
          strokeWidth="1.75"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    );
  }
  if (status === "err") {
    return (
      <svg
        width="12"
        height="12"
        viewBox="0 0 16 16"
        fill="none"
        aria-hidden="true"
        className="a2a-step-glyph"
      >
        <path
          d="M4.5 4.5L11.5 11.5M11.5 4.5L4.5 11.5"
          stroke="currentColor"
          strokeWidth="1.75"
          strokeLinecap="round"
        />
      </svg>
    );
  }
  if (status === "waiting") {
    return (
      <svg
        width="12"
        height="12"
        viewBox="0 0 16 16"
        fill="none"
        aria-hidden="true"
        className="a2a-step-glyph"
      >
        <path
          d="M6 4V12M10 4V12"
          stroke="currentColor"
          strokeWidth="1.8"
          strokeLinecap="round"
        />
      </svg>
    );
  }
  return (
    <svg
      width="12"
      height="12"
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
      className="a2a-step-glyph"
    >
      <circle
        cx="8"
        cy="8"
        r="5.25"
        stroke="currentColor"
        strokeOpacity="0.3"
        strokeWidth="1.6"
      />
      <path
        d="M8 2.75A5.25 5.25 0 0 1 13.25 8"
        stroke="currentColor"
        strokeWidth="1.7"
        strokeLinecap="round"
      />
    </svg>
  );
};

const ChevronSmall: React.FC<{ open: boolean }> = ({ open }) => (
  <svg
    width="11"
    height="11"
    viewBox="0 0 16 16"
    fill="none"
    aria-hidden="true"
    style={{
      flexShrink: 0,
      transform: open ? "rotate(90deg)" : "rotate(0deg)",
      transition: "transform 0.14s ease",
    }}
  >
    <path
      d="M6 3.75L10.25 8L6 12.25"
      stroke="currentColor"
      strokeWidth="1.7"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
  </svg>
);

export const LiveActivityCard: React.FC<LiveActivityCardProps> = ({
  activeRun,
  agentTitle,
  tasks,
  threadEvents,
  reasoningText = null,
  cancelling,
  onCancel,
  onOpenThread,
}) => {
  const [elapsedMs, setElapsedMs] = useState(() =>
    Math.max(0, Date.now() - Date.parse(activeRun.started_at))
  );
  const [stopArmed, setStopArmed] = useState(false);
  const [traceExpanded, setTraceExpanded] = useState(false);

  useEffect(() => {
    setStopArmed(false);
    setTraceExpanded(false);
    const guardTimer = window.setTimeout(() => setStopArmed(true), 650);
    return () => window.clearTimeout(guardTimer);
  }, [activeRun.id]);

  useEffect(() => {
    const startMs = Date.parse(activeRun.started_at);
    const update = () => setElapsedMs(Math.max(0, Date.now() - startMs));
    update();
    const timer = window.setInterval(update, 250);
    return () => window.clearInterval(timer);
  }, [activeRun.id, activeRun.started_at]);

  const correlatedTasks = useMemo(
    () =>
      tasks
        .filter(
          (t) =>
            t.correlation_id === activeRun.correlation_id &&
            t.child_run_id !== activeRun.id
        )
        .sort((a, b) => a.created_at.localeCompare(b.created_at)),
    [tasks, activeRun.correlation_id, activeRun.id]
  );

  const directToolSteps = useMemo(() => {
    if (correlatedTasks.length > 0) return [];
    const runStartMs = Date.parse(activeRun.started_at);
    const relevant = threadEvents
      .filter((e) => {
        if (
          e.kind !== "tool_call_started" &&
          e.kind !== "tool_call_completed" &&
          e.kind !== "subagent_event"
        ) {
          return false;
        }
        if (e.run_id && e.run_id === activeRun.id) return true;
        if (
          !e.run_id &&
          e.thread_id === activeRun.thread_id &&
          !Number.isNaN(runStartMs) &&
          Date.parse(e.created_at) >= runStartMs - 2000
        ) {
          return true;
        }
        return false;
      })
      .slice()
      .reverse();

    const byTool = new Map<
      string,
      { id: string; tool: string; detail?: string; status: "running" | "ok" | "err" }
    >();
    for (const evt of relevant) {
      const payload = (evt.payload ?? {}) as {
        tool?: string;
        tool_name?: string;
        name?: string;
        agent?: string;
        event_type?: string;
        subagent_id?: string;
        subagent_name?: string;
        ok?: boolean;
        success?: boolean;
        status?: string;
        summary?: string;
        command?: string;
        path?: string;
        message?: string;
        task?: string;
      };
      const rawDetail =
        payload.summary || payload.command || payload.path || payload.message || payload.task;
      const detail =
        typeof rawDetail === "string" && rawDetail.trim()
          ? rawDetail.trim().replace(/\s+/g, " ").slice(0, 72)
          : undefined;

      if (evt.kind === "subagent_event") {
        const subName =
          payload.subagent_name ||
          payload.subagent_id ||
          payload.agent ||
          payload.name ||
          "subagent";
        const isDone =
          payload.event_type === "subagent.completed" ||
          payload.status === "completed" ||
          payload.status === "done" ||
          payload.ok === true;
        const isErr =
          payload.event_type === "subagent.failed" ||
          payload.status === "failed" ||
          payload.ok === false;
        const entries = Array.from(byTool.entries()).reverse();
        const match = entries.find(
          ([, val]) => val.tool === subName && val.status === "running"
        );
        if (match && (isDone || isErr)) {
          match[1].status = isErr ? "err" : "ok";
          if (detail) match[1].detail = detail;
        } else {
          byTool.set(`sub-${subName}-${evt.id}`, {
            id: evt.id,
            tool: subName,
            detail,
            status: isErr ? "err" : isDone ? "ok" : "running",
          });
        }
        continue;
      }

      const toolName = payload.tool || payload.tool_name || payload.name || "tool";
      if (evt.kind === "tool_call_started") {
        byTool.set(`${toolName}-${evt.id}`, {
          id: evt.id,
          tool: toolName,
          detail,
          status: "running",
        });
      } else if (evt.kind === "tool_call_completed") {
        const failed = payload.ok === false || payload.success === false;
        const entries = Array.from(byTool.entries()).reverse();
        const match = entries.find(
          ([, val]) => val.tool === toolName && val.status === "running"
        );
        if (match) {
          match[1].status = failed ? "err" : "ok";
          if (detail && !match[1].detail) match[1].detail = detail;
        } else {
          byTool.set(`${toolName}-${evt.id}`, {
            id: evt.id,
            tool: toolName,
            detail,
            status: failed ? "err" : "ok",
          });
        }
      }
    }
    return Array.from(byTool.values()).slice(-8);
  }, [correlatedTasks.length, threadEvents, activeRun.id, activeRun.thread_id, activeRun.started_at]);

  const elapsedLabel = formatElapsed(elapsedMs);
  const activeTasks = correlatedTasks.filter(
    (t) => t.state === "submitted" || t.state === "working"
  );
  const activeSubCount = activeTasks.length;
  const waitingSubCount = correlatedTasks.filter(
    (t) => t.state === "input-required"
  ).length;
  const runningDirectStep = directToolSteps
    .slice()
    .reverse()
    .find((s) => s.status === "running");

  const isWaiting =
    activeRun.status === "waiting_approval" ||
    activeRun.status === "waiting_input" ||
    activeRun.status === "waiting_auth" ||
    waitingSubCount > 0;

  const phaseLabel = useMemo(() => {
    if (activeRun.status === "waiting_approval") {
      return `${agentTitle} · awaiting approval`;
    }
    if (activeRun.status === "waiting_input") {
      return `${agentTitle} · awaiting input`;
    }
    if (activeRun.status === "waiting_auth") {
      return `${agentTitle} · awaiting sign-in`;
    }
    if (correlatedTasks.length > 0) {
      if (activeSubCount > 1) {
        return `${agentTitle} · running ${activeSubCount} sub-tasks`;
      }
      if (activeSubCount === 1) {
        return `${agentTitle} · delegating to ${activeTasks[0].to_agent_name}`;
      }
      if (waitingSubCount > 0) {
        return `${agentTitle} · sub-task awaiting approval`;
      }
      return `${agentTitle} · synthesizing results`;
    }
    if (runningDirectStep) {
      return runningDirectStep.detail
        ? `${agentTitle} · ${runningDirectStep.tool} (${runningDirectStep.detail})`
        : `${agentTitle} · calling ${runningDirectStep.tool}`;
    }
    if (activeRun.steps_taken > 0) {
      return `${agentTitle} · step ${activeRun.steps_taken}`;
    }
    return `${agentTitle} · thinking`;
  }, [
    activeRun.status,
    activeRun.steps_taken,
    agentTitle,
    correlatedTasks.length,
    activeSubCount,
    activeTasks,
    waitingSubCount,
    runningDirectStep,
  ]);

  const totalTraceCount =
    correlatedTasks.length > 0 ? correlatedTasks.length : directToolSteps.length;
  const hasTrace = totalTraceCount > 0;

  return (
    <div
      className="live-activity-card"
      role="status"
      aria-live="polite"
      style={{
        padding: "9px 12px",
        gap: traceExpanded && hasTrace ? "9px" : "0px",
        borderLeftColor: isWaiting ? "var(--warn)" : undefined,
      }}
    >
      <div className="live-activity-header">
        <div className="live-activity-title-row" style={{ gap: "9px", flex: 1 }}>
          <span
            className="live-pulse-dot"
            aria-hidden="true"
            style={
              isWaiting
                ? { background: "var(--warn)", animation: "none" }
                : undefined
            }
          />
          <div className="live-activity-titles" style={{ gap: "1px", flex: 1 }}>
            <div
              style={{
                display: "flex",
                alignItems: "center",
                flexWrap: "wrap",
                gap: "8px",
                minWidth: 0,
              }}
            >
              <strong className="live-activity-headline truncate">{phaseLabel}</strong>
              {correlatedTasks.length > 0 && (
                <span
                  style={{
                    fontSize: "10.5px",
                    fontWeight: 600,
                    padding: "1px 6px",
                    borderRadius: "999px",
                    border: "1px solid var(--border)",
                    background: "var(--bg-0)",
                    color: activeSubCount > 0 ? "var(--text-0)" : "var(--text-1)",
                    whiteSpace: "nowrap",
                  }}
                >
                  {activeSubCount > 0
                    ? `${activeSubCount}/${correlatedTasks.length} active`
                    : `${correlatedTasks.length} sub-task${correlatedTasks.length === 1 ? "" : "s"}`}
                </span>
              )}
              {activeRun.dry_run && (
                <span
                  style={{
                    fontSize: "10.5px",
                    fontWeight: 600,
                    padding: "1px 5px",
                    borderRadius: "4px",
                    border: "1px solid var(--border)",
                    background: "var(--bg-0)",
                    color: "var(--text-1)",
                  }}
                >
                  dry-run
                </span>
              )}
            </div>

            <span
              className="muted"
              style={{
                fontVariantNumeric: "tabular-nums",
                fontSize: "11px",
              }}
            >
              {elapsedLabel}
              {correlatedTasks.length > 0 ? " · a2a/1.0" : ""}
              {correlatedTasks.length === 0 && directToolSteps.length > 0
                ? ` · ${directToolSteps.length} tool step${directToolSteps.length === 1 ? "" : "s"}`
                : ""}
            </span>
            {reasoningText && reasoningText.trim() && (
              <span
                className="live-reasoning-preview truncate"
                title={reasoningText.trim()}
              >
                {reasoningText.trim().split("\n").pop()?.slice(0, 120)}
              </span>
            )}
          </div>
        </div>

        <div className="inline-actions" style={{ flexShrink: 0, gap: "6px" }}>
          {hasTrace && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => setTraceExpanded((prev) => !prev)}
              aria-expanded={traceExpanded}
              style={{
                display: "inline-flex",
                alignItems: "center",
                gap: "4px",
              }}
            >
              <ChevronSmall open={traceExpanded} />
              <span>
                {traceExpanded
                  ? "Hide trace"
                  : correlatedTasks.length > 0
                    ? `Trace (${correlatedTasks.length})`
                    : `Steps (${directToolSteps.length})`}
              </span>
            </button>
          )}

          <button
            type="button"
            className="btn-stop btn-xs"
            disabled={cancelling || !stopArmed}
            onClick={() => onCancel(activeRun.id)}
            title="Stop this run and all active sub-agents immediately"
            style={{
              display: "inline-flex",
              alignItems: "center",
              gap: "5px",
            }}
          >
            <svg width="9" height="9" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
              <rect x="1.5" y="1.5" width="7" height="7" rx="1.2" />
            </svg>
            <span>{cancelling ? "Stopping..." : "Stop"}</span>
          </button>
        </div>
      </div>

      {traceExpanded && correlatedTasks.length > 0 && (
        <div className="a2a-tree">
          {correlatedTasks.map((task) => (
            <div key={task.id} className={`a2a-node a2a-state-${task.state}`}>
              <div className="a2a-node-head">
                <div className="a2a-node-title">
                  <span className="a2a-branch" aria-hidden="true">
                    ↳
                  </span>
                  <strong>{task.to_agent_name}</strong>
                  <span className={`a2a-state-label a2a-label-${task.state}`}>
                    {formatStateLabel(task.state)}
                  </span>
                </div>
                {onOpenThread && (
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => onOpenThread(task.target_thread_id)}
                    title={`Inspect ${task.to_agent_name} thread`}
                  >
                    Thread ↗
                  </button>
                )}
              </div>

              {task.status_message && (
                <div className="a2a-node-status">{task.status_message}</div>
              )}

              {task.steps.length > 0 && (
                <div className="a2a-step-list">
                  {task.steps.slice(-5).map((step) => (
                    <div key={step.id} className={`a2a-step-row a2a-step-${step.status}`}>
                      <StepStatusIcon status={step.status} />
                      <span className="a2a-step-label">{step.label}</span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {traceExpanded && correlatedTasks.length === 0 && directToolSteps.length > 0 && (
        <div className="a2a-step-list live-direct-steps">
          {directToolSteps.map((step) => (
            <div key={step.id} className={`a2a-step-row a2a-step-${step.status}`}>
              <StepStatusIcon status={step.status} />
              <span className="a2a-step-label">
                {step.status === "running"
                  ? `Running ${step.tool}`
                  : step.status === "err"
                    ? `Failed ${step.tool}`
                    : `Completed ${step.tool}`}
                {step.detail ? ` — ${step.detail}` : ""}
              </span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
};
