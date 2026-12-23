import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type { ApprovalDecisionPayload } from "../lib/client";
import { emitToast } from "../lib/toast";
import type {
  ApprovalRecord,
  SwarmRecord,
  TaskRecord,
  TodayBriefingResponse,
} from "../types/jarvis";
import { MarkdownBody } from "./MarkdownBody";
import { DeliverableActions } from "./DeliverableActions";
import "./TodayView.css";

export interface TodayViewProps {
  preferredName?: string | null;
  /** Bump to refresh when approvals / runs / swarms / KB change elsewhere. */
  todayRevision?: number;
  onOpenThread: (threadId: string) => void;
  onOpenSwarmBoard: (swarmId?: string) => void;
  onOpenMemoryPage: (path?: string) => void;
  onOpenAutomations: () => void;
  onOpenQuickCommand: (initialMode?: "ask" | "capture") => void;
  onDecideApproval: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onOpenApprovals?: () => void;
  livePendingApprovals?: ApprovalRecord[];
  onTriggerAgent: (agentId: string) => Promise<void>;
}

function greetingFor(date: Date): string {
  const h = date.getHours();
  if (h < 5) return "Good evening";
  if (h < 12) return "Good morning";
  if (h < 18) return "Good afternoon";
  return "Good evening";
}

function formatRelative(iso?: string | null, nowMs: number = Date.now()): string {
  if (!iso) return "";
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  const sec = Math.max(0, Math.floor((nowMs - ts) / 1000));
  if (sec < 45) return "just now";
  const min = Math.floor(sec / 60);
  if (min < 60) return `${Math.max(1, min)}m ago`;
  const hr = Math.floor(min / 60);
  if (hr < 24) return `${hr}h ago`;
  const days = Math.floor(hr / 24);
  if (days < 7) return `${days}d ago`;
  return new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function formatNextRun(iso?: string | null, nowMs: number = Date.now()): string {
  if (!iso) return "";
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  const diffMin = Math.round((ts - nowMs) / 60000);
  const d = new Date(ts);
  const time = d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  if (diffMin <= 0) return "Due now";
  if (diffMin < 60) return `In ${diffMin}m`;
  if (diffMin < 12 * 60) {
    const h = Math.floor(diffMin / 60);
    const m = diffMin % 60;
    return m === 0 ? `In ${h}h` : `In ${h}h ${m}m`;
  }
  const now = new Date(nowMs);
  const startToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  if (ts >= startToday && ts < startToday + 86_400_000) return `Today ${time}`;
  if (ts >= startToday + 86_400_000 && ts < startToday + 2 * 86_400_000) return `Tomorrow ${time}`;
  return `${d.toLocaleDateString(undefined, { weekday: "short", month: "short", day: "numeric" })} ${time}`;
}

function statusTone(status: string): "ok" | "warn" | "err" | "live" | "idle" {
  switch (status) {
    case "completed":
    case "done":
      return "ok";
    case "failed":
    case "error":
      return "err";
    case "running":
    case "working":
    case "active":
      return "live";
    case "waiting_approval":
    case "waiting_input":
    case "waiting_auth":
    case "paused":
      return "warn";
    default:
      return "idle";
  }
}

function plural(n: number, one: string, many?: string): string {
  return `${n} ${n === 1 ? one : many ?? `${one}s`}`;
}

function swarmProgress(swarm: SwarmRecord): { working: number; done: number; total: number } {
  const workers = swarm.workers ?? [];
  return {
    working: workers.filter((w) => w.status === "working").length,
    done: workers.filter((w) => w.status === "done").length,
    total: workers.length,
  };
}

function approvalLabel(toolName: string): string {
  return toolName.replace(/[_.-]+/g, " ");
}

function formatTaskDue(
  dueAt?: string | null,
  nowMs: number = Date.now()
): { label: string; tone: "err" | "warn" | "idle" } {
  if (!dueAt) return { label: "No due date", tone: "idle" };
  const ts = Date.parse(dueAt);
  if (Number.isNaN(ts)) return { label: "No due date", tone: "idle" };
  if (ts < nowMs) return { label: "Overdue", tone: "err" };
  const d = new Date(ts);
  const now = new Date(nowMs);
  const startToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const time = d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  if (ts >= startToday && ts < startToday + 86_400_000) {
    return { label: `Today ${time}`, tone: "warn" };
  }
  if (ts >= startToday + 86_400_000 && ts < startToday + 2 * 86_400_000) {
    return { label: `Tomorrow ${time}`, tone: "idle" };
  }
  return {
    label: d.toLocaleDateString(undefined, { month: "short", day: "numeric" }),
    tone: "idle",
  };
}

export const TodayView: React.FC<TodayViewProps> = ({
  preferredName,
  todayRevision = 0,
  onOpenThread,
  onOpenSwarmBoard,
  onOpenMemoryPage,
  onOpenAutomations,
  onOpenQuickCommand,
  onDecideApproval,
  onOpenApprovals,
  livePendingApprovals,
  onTriggerAgent,
}) => {
  const [data, setData] = useState<TodayBriefingResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [generating, setGenerating] = useState(false);
  const [generatedThreadId, setGeneratedThreadId] = useState<string | null>(null);
  const [busyKeys, setBusyKeys] = useState<Set<string>>(new Set());
  const [now, setNow] = useState(() => Date.now());
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const load = useCallback(async (silent: boolean) => {
    if (!silent) setLoading(true);
    try {
      const res = await jarvisClient.getTodayBriefing();
      if (!mountedRef.current) return;
      setData(res);
      setError(null);
    } catch (e) {
      if (!mountedRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mountedRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load(false);
  }, [load]);

  const firstRevision = useRef(todayRevision);
  useEffect(() => {
    if (firstRevision.current === todayRevision) return;
    firstRevision.current = todayRevision;
    void load(true);
  }, [todayRevision, load]);

  useEffect(() => {
    const id = window.setInterval(() => {
      setNow(Date.now());
    }, 30_000);
    const refresh = window.setInterval(() => {
      void load(true);
    }, 60_000);
    return () => {
      window.clearInterval(id);
      window.clearInterval(refresh);
    };
  }, [load]);

  const withBusy = useCallback(async (key: string, fn: () => Promise<void>) => {
    setBusyKeys((prev) => new Set(prev).add(key));
    try {
      await fn();
    } catch (e) {
      if (mountedRef.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mountedRef.current) {
        setBusyKeys((prev) => {
          const next = new Set(prev);
          next.delete(key);
          return next;
        });
      }
    }
  }, []);

  const handleGenerate = useCallback(async () => {
    setGenerating(true);
    setError(null);
    try {
      const res = await jarvisClient.generateTodayBriefing();
      if (!mountedRef.current) return;
      setGeneratedThreadId(res.thread_id);
      void load(true);
    } catch (e) {
      if (mountedRef.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mountedRef.current) setGenerating(false);
    }
  }, [load]);

  const decide = useCallback(
    (approvalId: string, approved: boolean) =>
      withBusy(`approval:${approvalId}`, async () => {
        await onDecideApproval(approvalId, {
          approved,
          scope: "once",
          note: approved ? undefined : "Denied from Today",
        });
        await load(true);
      }),
    [onDecideApproval, load, withBusy]
  );

  const runNow = useCallback(
    (agentId: string) =>
      withBusy(`run:${agentId}`, async () => {
        await onTriggerAgent(agentId);
        await load(true);
      }),
    [onTriggerAgent, load, withBusy]
  );

  const completeTask = useCallback(
    (task: TaskRecord) =>
      withBusy(`task:${task.id}`, async () => {
        await jarvisClient.updateTask(task.id, { status: "done" });
        emitToast({ kind: "ok", title: "Completed task", detail: task.title });
        await load(true);
      }),
    [load, withBusy]
  );

  const snoozeTask = useCallback(
    (task: TaskRecord) =>
      withBusy(`task:${task.id}`, async () => {
        await jarvisClient.updateTask(task.id, { snooze_minutes: 60 });
        emitToast({ kind: "info", title: "Snoozed 1 hour", detail: task.title });
        await load(true);
      }),
    [load, withBusy]
  );

  const nowDate = useMemo(() => new Date(now), [now]);
  const dateLabel = nowDate.toLocaleDateString(undefined, {
    weekday: "long",
    month: "short",
    day: "numeric",
  });
  const name = preferredName?.trim();
  const greeting = `${greetingFor(nowDate)}${name ? `, ${name}` : ""}`;

  const approvals = livePendingApprovals ?? data?.pending_approvals ?? [];
  const clarifications = data?.pending_clarifications ?? [];
  const recentRuns = data?.recent_runs ?? [];
  const failedRuns = recentRuns.filter((r) => r.status === "failed").slice(0, 4);
  const upcoming = data?.upcoming_automations ?? [];
  const swarms = data?.active_swarms ?? [];
  const wikiPages = data?.recent_wiki_pages ?? [];
  const uncompiled = data?.uncompiled_raw_count ?? 0;
  const briefing = data?.latest_briefing;
  const pendingTasks = data?.pending_tasks ?? [];
  const taskSummary = data?.task_summary;
  const openTasksCount = taskSummary?.open ?? pendingTasks.length;
  const overdueTasksCount = taskSummary?.overdue ?? 0;

  const startOfToday = new Date(nowDate.getFullYear(), nowDate.getMonth(), nowDate.getDate()).getTime();
  const runsToday = recentRuns.filter((r) => Date.parse(r.started_at) >= startOfToday).length;

  const needsAttention = approvals.length > 0 || clarifications.length > 0 || failedRuns.length > 0;
  const briefingThreadId = generatedThreadId ?? briefing?.thread_id ?? null;

  const kpis: Array<{ label: string; tone?: "err" }> = [
    { label: `${plural(approvals.length + clarifications.length, "item")} waiting` },
    ...(openTasksCount > 0 ? [{ label: `${plural(openTasksCount, "task")} open` }] : []),
    ...(overdueTasksCount > 0
      ? [{ label: `${overdueTasksCount} overdue`, tone: "err" as const }]
      : []),
    { label: `${plural(swarms.length, "active swarm")}` },
    { label: `${plural(runsToday, "run")} today` },
    { label: `${plural(uncompiled, "uncompiled note")}` },
  ];

  return (
    <div className="today-root">
      <div className="today-scroll">
        <div className="today-inner">
          <header className="today-hero">
            <div className="today-hero-text">
              <div className="today-date">{dateLabel}</div>
              <h1 className="today-greeting">{greeting}</h1>
              <div className="today-kpis" aria-label="Today at a glance">
                {kpis.map((k, i) => (
                  <React.Fragment key={k.label}>
                    {i > 0 && <span className="today-kpi-dot" aria-hidden="true">·</span>}
                    <span className={k.tone === "err" ? "today-kpi today-kpi-err" : "today-kpi"}>
                      {k.label}
                    </span>
                  </React.Fragment>
                ))}
              </div>
            </div>
            <div className="today-hero-actions">
              <button
                type="button"
                className="btn-primary today-btn"
                onClick={() => void handleGenerate()}
                disabled={generating}
              >
                {generating ? (
                  <>
                    <span className="today-spinner" aria-hidden="true" />
                    Generating…
                  </>
                ) : (
                  "Generate Briefing"
                )}
              </button>
              <button type="button" className="btn-secondary today-btn" onClick={() => onOpenQuickCommand("capture")}>
                Quick Capture
              </button>
              <button type="button" className="btn-secondary today-btn" onClick={() => onOpenQuickCommand("ask")}>
                Quick Command <kbd className="today-kbd">Alt+Space</kbd>
              </button>
            </div>
          </header>

          {generatedThreadId && (
            <div className="today-banner today-banner-ok" role="status">
              <span>Briefing is being prepared in a new thread.</span>
              <button type="button" className="today-link" onClick={() => onOpenThread(generatedThreadId)}>
                Open briefing thread ↗
              </button>
            </div>
          )}
          {error && (
            <div className="today-banner today-banner-err" role="alert">
              <span>{error}</span>
              <button type="button" className="today-link" onClick={() => void load(false)}>
                Retry
              </button>
            </div>
          )}

          {loading && !data ? (
            <div className="today-loading">
              <span className="today-spinner" aria-hidden="true" /> Loading your day…
            </div>
          ) : (
            <div className="today-grid">
              <div className="today-col today-col-primary">
                {needsAttention && (
                  <section className="today-section today-attention">
                    <h2 className="today-section-title">Needs your attention</h2>
                    <ul className="today-list">
                      {onOpenApprovals && approvals.length > 0 ? (
                        <li className="today-row today-row-attn">
                          <span className="today-dot today-dot-warn" aria-hidden="true" />
                          <div className="today-row-main">
                            <div className="today-row-title">
                              {plural(approvals.length, "approval")} waiting for your decision
                            </div>
                            <div className="today-row-sub">
                              Latest: <code>{approvalLabel(approvals[0].tool_name)}</code>
                              {approvals[0].reason ? ` — ${approvals[0].reason}` : ""}
                            </div>
                          </div>
                          <div className="today-row-actions">
                            <button
                              type="button"
                              className="btn-primary btn-xs"
                              onClick={onOpenApprovals}
                            >
                              Review in Activity →
                            </button>
                          </div>
                        </li>
                      ) : (
                        approvals.map((a) => {
                          const busy = busyKeys.has(`approval:${a.id}`);
                          return (
                            <li key={a.id} className="today-row today-row-attn">
                              <span className="today-dot today-dot-warn" aria-hidden="true" />
                              <div className="today-row-main">
                                <div className="today-row-title">
                                  Approve <code>{approvalLabel(a.tool_name)}</code>?
                                </div>
                                <div className="today-row-sub">
                                  {a.reason || `Requested by ${a.agent_id}`}
                                </div>
                              </div>
                              <div className="today-row-actions">
                                <button
                                  type="button"
                                  className="btn-primary btn-xs"
                                  disabled={busy}
                                  onClick={() => void decide(a.id, true)}
                                >
                                  Approve once
                                </button>
                                <button
                                  type="button"
                                  className="btn-secondary btn-xs"
                                  disabled={busy}
                                  onClick={() => void decide(a.id, false)}
                                >
                                  Deny
                                </button>
                                <button
                                  type="button"
                                  className="btn-ghost btn-xs"
                                  onClick={() => onOpenThread(a.thread_id)}
                                >
                                  Open
                                </button>
                              </div>
                            </li>
                          );
                        })
                      )}
                      {clarifications.map((c) => (
                        <li key={c.id} className="today-row today-row-attn">
                          <span className="today-dot today-dot-warn" aria-hidden="true" />
                          <div className="today-row-main">
                            <div className="today-row-title">{c.agent_name} has a question</div>
                            <div className="today-row-sub">{c.question}</div>
                          </div>
                          <div className="today-row-actions">
                            <button type="button" className="btn-secondary btn-xs" onClick={() => onOpenThread(c.thread_id)}>
                              Open thread
                            </button>
                          </div>
                        </li>
                      ))}
                      {failedRuns.map((r) => (
                        <li key={r.run_id} className="today-row today-row-attn">
                          <span className="today-dot today-dot-err" aria-hidden="true" />
                          <div className="today-row-main">
                            <div className="today-row-title">{r.agent_name} failed</div>
                            <div className="today-row-sub">{r.summary || "The run ended with an error."}</div>
                          </div>
                          <div className="today-row-actions">
                            <button type="button" className="btn-secondary btn-xs" onClick={() => onOpenThread(r.thread_id)}>
                              Open thread
                            </button>
                          </div>
                        </li>
                      ))}
                    </ul>
                  </section>
                )}

                <section className="today-section today-briefing">
                  <div className="today-section-head">
                    <h2 className="today-section-title">Today&rsquo;s executive briefing</h2>
                    {briefing?.available && (
                      <div className="today-section-tools">
                        {briefing.generated_at && (
                          <span className="today-muted">{formatRelative(briefing.generated_at, now)}</span>
                        )}
                        {briefingThreadId && (
                          <button type="button" className="today-link" onClick={() => onOpenThread(briefingThreadId)}>
                            Open Briefing Thread ↗
                          </button>
                        )}
                        {briefing.content && (
                          <DeliverableActions
                            content={briefing.content}
                            title="Today Executive Briefing"
                          />
                        )}
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          disabled={generating}
                          onClick={() => void handleGenerate()}
                        >
                          {generating ? "Generating…" : "Regenerate"}
                        </button>
                      </div>
                    )}
                  </div>
                  {briefing?.available && briefing.content ? (
                    <div className="today-briefing-body">
                      <MarkdownBody
                        content={briefing.content}
                        onOpenWikiLink={(target) => onOpenMemoryPage(target)}
                      />
                    </div>
                  ) : (
                    <div className="today-empty today-empty-hero">
                      <div className="today-empty-title">No briefing yet today</div>
                      <p className="today-empty-text">
                        Jarvis can summarize overnight activity, pending decisions, and what&rsquo;s coming up into one
                        calm page.
                      </p>
                      <button
                        type="button"
                        className="btn-primary today-btn"
                        disabled={generating}
                        onClick={() => void handleGenerate()}
                      >
                        {generating ? "Generating…" : "Generate Today\u2019s Briefing"}
                      </button>
                    </div>
                  )}
                </section>

                <section className="today-section">
                  <div className="today-section-head">
                    <h2 className="today-section-title">Overnight &amp; recent activity</h2>
                    <button type="button" className="today-link" onClick={onOpenAutomations}>
                      All automations →
                    </button>
                  </div>
                  {recentRuns.length === 0 ? (
                    <div className="today-empty">No automation runs yet.</div>
                  ) : (
                    <ul className="today-timeline">
                      {recentRuns.slice(0, 10).map((r) => (
                        <li key={r.run_id}>
                          <button type="button" className="today-run" onClick={() => onOpenThread(r.thread_id)}>
                            <span className={`today-dot today-dot-${statusTone(r.status)}`} aria-hidden="true" />
                            <span className="today-run-main">
                              <span className="today-run-head">
                                <span className="today-run-name">{r.agent_name}</span>
                                <span className="today-muted">{formatRelative(r.finished_at ?? r.started_at, now)}</span>
                              </span>
                              {r.summary && <span className="today-run-summary">{r.summary}</span>}
                            </span>
                          </button>
                        </li>
                      ))}
                    </ul>
                  )}
                </section>
              </div>

              <aside className="today-col today-col-rail">
                <section className="today-section today-tasks-card">
                  <div className="today-section-head">
                    <h2 className="today-section-title">Pending tasks</h2>
                    {openTasksCount > 0 && (
                      <span className="today-muted">
                        {openTasksCount} open
                        {overdueTasksCount > 0 ? ` · ${overdueTasksCount} overdue` : ""}
                      </span>
                    )}
                  </div>
                  {pendingTasks.length === 0 ? (
                    <div className="today-empty">
                      No pending tasks — tell Jarvis your pending work &amp; due dates in any chat thread.
                    </div>
                  ) : (
                    <ul className="today-task-list">
                      {pendingTasks.map((task) => {
                        const busy = busyKeys.has(`task:${task.id}`);
                        const due = formatTaskDue(task.due_at, now);
                        const canSnooze = Boolean(task.due_at || task.remind_at);
                        return (
                          <li key={task.id} className="today-task-row">
                            <button
                              type="button"
                              className="today-task-check"
                              aria-label={`Complete task: ${task.title}`}
                              title="Mark done"
                              disabled={busy}
                              onClick={() => void completeTask(task)}
                            >
                              <span className="today-task-check-box" aria-hidden="true" />
                            </button>
                            <div className="today-task-main">
                              <div className="today-task-title-line">
                                <span
                                  className={`today-task-prio today-task-prio-${task.priority}`}
                                  title={`Priority: ${task.priority}`}
                                  aria-hidden="true"
                                />
                                <span className="today-task-title">{task.title}</span>
                              </div>
                              <div className="today-task-meta">
                                {task.project && (
                                  <span className="today-task-project">{task.project}</span>
                                )}
                                <span className={`today-task-due today-task-due-${due.tone}`}>
                                  {due.label}
                                </span>
                              </div>
                            </div>
                            {canSnooze && (
                              <button
                                type="button"
                                className="today-task-snooze"
                                title="Snooze 1 hour"
                                disabled={busy}
                                onClick={() => void snoozeTask(task)}
                              >
                                +1h
                              </button>
                            )}
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </section>

                <section className="today-section">
                  <div className="today-section-head">
                    <h2 className="today-section-title">Active swarms</h2>
                    <button type="button" className="today-link" onClick={() => onOpenSwarmBoard()}>
                      Board →
                    </button>
                  </div>
                  {swarms.length === 0 ? (
                    <div className="today-empty">No swarms running.</div>
                  ) : (
                    <ul className="today-list">
                      {swarms.map((s) => {
                        const p = swarmProgress(s);
                        return (
                          <li key={s.id}>
                            <button type="button" className="today-card" onClick={() => onOpenSwarmBoard(s.id)}>
                              <span className="today-card-head">
                                <span className={`today-dot today-dot-${statusTone(s.status)}`} aria-hidden="true" />
                                <span className="today-card-title">{s.title}</span>
                              </span>
                              <span className="today-muted">
                                {p.working} working · {p.done} done
                                {p.total > 0 ? ` · ${p.total} total` : ""}
                              </span>
                            </button>
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </section>

                <section className="today-section">
                  <div className="today-section-head">
                    <h2 className="today-section-title">Upcoming schedule</h2>
                  </div>
                  {upcoming.length === 0 ? (
                    <div className="today-empty">Nothing scheduled.</div>
                  ) : (
                    <ul className="today-list">
                      {upcoming.slice(0, 6).map((u) => {
                        const busy = busyKeys.has(`run:${u.agent_id}`);
                        const when = formatNextRun(u.next_run_at, now);
                        return (
                          <li key={u.agent_id} className="today-row">
                            <div className="today-row-main">
                              <div className="today-row-title">{u.agent_name}</div>
                              <div className="today-row-sub">
                                {when ? <strong className="today-when">{when}</strong> : null}
                                {when && u.schedule_label ? " · " : ""}
                                {u.schedule_label}
                              </div>
                            </div>
                            <div className="today-row-actions">
                              <button
                                type="button"
                                className="btn-secondary btn-xs"
                                disabled={busy}
                                onClick={() => void runNow(u.agent_id)}
                              >
                                {busy ? "Starting…" : "Run now"}
                              </button>
                            </div>
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </section>

                <section className="today-section">
                  <div className="today-section-head">
                    <h2 className="today-section-title">Knowledge &amp; memory</h2>
                    <button type="button" className="today-link" onClick={() => onOpenMemoryPage()}>
                      Open →
                    </button>
                  </div>
                  {uncompiled > 0 && (
                    <button type="button" className="today-badge" onClick={() => onOpenMemoryPage()}>
                      {uncompiled} raw {uncompiled === 1 ? "note" : "notes"} ready to compile →
                    </button>
                  )}
                  {wikiPages.length === 0 ? (
                    <div className="today-empty">No wiki pages yet. Capture a note to get started.</div>
                  ) : (
                    <ul className="today-list">
                      {wikiPages.slice(0, 6).map((w) => (
                        <li key={w.path}>
                          <button type="button" className="today-wiki" onClick={() => onOpenMemoryPage(w.path)}>
                            <span className="today-wiki-title">{w.title}</span>
                            <span className="today-muted">
                              {w.category} · {formatRelative(w.updated_at, now)}
                            </span>
                          </button>
                        </li>
                      ))}
                    </ul>
                  )}
                </section>
              </aside>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};

export default TodayView;
