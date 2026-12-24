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
import {
  copyRichHtml,
  downloadTextFile,
  extractFirstMarkdownTableCsv,
  markdownToRichHtml,
  markdownToWordDoc,
  stripInlineMarkdown,
} from "./DeliverableActions";
import { MarkdownBody } from "./MarkdownBody";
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
  /** Submit a prompt from the inline Home bar directly into Jarvis Main Stream. */
  onAskJarvis?: (prompt: string) => Promise<void>;
  voiceOpen?: boolean;
  onToggleVoice?: () => void;
  activeMissionsCount?: number;
  activeMissionsSlot?: React.ReactNode;
  deliverablesSlot?: React.ReactNode;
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

/**
 * Strip markdown block/inline formatting into a crisp plain-text preview for activity rows
 * so raw syntax like `**Status:** - **Thread reminder:**` never appears unrendered.
 */
function formatCleanActivityPreview(raw: string): string {
  const withoutFences = raw
    .replace(/\r\n/g, "\n")
    .replace(/```[\w-]*\n?([\s\S]*?)```/g, " $1 ");

  const lines = withoutFences
    .split("\n")
    .map((line) => {
      let cleaned = line.trim();
      if (!cleaned || /^[-*_]{3,}$/.test(cleaned)) return "";
      cleaned = cleaned.replace(/^#{1,6}\s+/, "");
      cleaned = cleaned.replace(/^>\s?/, "");
      cleaned = cleaned.replace(/^[-*+]\s+(\[(?: |x|X)\]\s+)?/, "");
      cleaned = cleaned.replace(/^\d+[.)]\s+/, "");
      cleaned = stripInlineMarkdown(cleaned);
      // Clean up any stray emphasis/bold markers (including underscored or unclosed pairs)
      cleaned = cleaned
        .replace(/__([^_]+)__/g, "$1")
        .replace(/(^|\s)_([^_\n]+)_(\s|$|[.,;:!?])/g, "$1$2$3")
        .replace(/~~([^~]+)~~/g, "$1")
        .replace(/\*\*+/g, "")
        .replace(/`+/g, "")
        // Collapse inline bullet separators like ": - " into cleaner punctuation
        .replace(/:\s+-\s+/g, ": ")
        .replace(/\s+-\s+/g, " · ")
        .replace(/\s+/g, " ")
        .trim();
      return cleaned;
    })
    .filter(Boolean);

  return lines.join(" · ").replace(/\s+/g, " ").trim();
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
  onAskJarvis,
  voiceOpen = false,
  onToggleVoice,
  activeMissionsCount = 0,
  activeMissionsSlot,
  deliverablesSlot,
}) => {
  const [data, setData] = useState<TodayBriefingResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [generating, setGenerating] = useState(false);
  const [generatedThreadId, setGeneratedThreadId] = useState<string | null>(null);
  const [busyKeys, setBusyKeys] = useState<Set<string>>(new Set());
  const [now, setNow] = useState(() => Date.now());
  const [promptInput, setPromptInput] = useState("");
  const [submittingPrompt, setSubmittingPrompt] = useState(false);
  const [briefingMenuOpen, setBriefingMenuOpen] = useState(false);
  const briefingMenuRef = useRef<HTMLDivElement>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (!briefingMenuOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (briefingMenuRef.current && !briefingMenuRef.current.contains(e.target as Node)) {
        setBriefingMenuOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setBriefingMenuOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [briefingMenuOpen]);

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
    setBriefingMenuOpen(false);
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

  const handlePromptSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = promptInput.trim();
    if (!trimmed || submittingPrompt) return;
    if (!onAskJarvis) {
      onOpenQuickCommand("ask");
      return;
    }
    setSubmittingPrompt(true);
    try {
      setPromptInput("");
      await onAskJarvis(trimmed);
    } catch (err) {
      if (mountedRef.current) {
        setPromptInput(trimmed);
        emitToast({
          kind: "err",
          title: "Could not send message",
          detail: err instanceof Error ? err.message : undefined,
        });
      }
    } finally {
      if (mountedRef.current) setSubmittingPrompt(false);
    }
  };

  const decide = useCallback(
    (approvalId: string, approved: boolean) =>
      withBusy(`approval:${approvalId}`, async () => {
        await onDecideApproval(approvalId, {
          approved,
          scope: "once",
          note: approved ? undefined : "Denied from Home",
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
  const upcoming = data?.upcoming_automations ?? [];
  const swarms = data?.active_swarms ?? [];
  const wikiPages = data?.recent_wiki_pages ?? [];
  const uncompiled = data?.uncompiled_raw_count ?? 0;
  const briefing = data?.latest_briefing;
  const pendingTasks = data?.pending_tasks ?? [];
  const taskSummary = data?.task_summary;
  const openTasksCount = taskSummary?.open ?? pendingTasks.length;
  const overdueTasksCount = taskSummary?.overdue ?? 0;

  const startOfToday = new Date(
    nowDate.getFullYear(),
    nowDate.getMonth(),
    nowDate.getDate()
  ).getTime();
  const runsToday = recentRuns.filter((r) => Date.parse(r.started_at) >= startOfToday).length;

  const pendingGateCount = approvals.length + clarifications.length;
  const needsAttention = pendingGateCount > 0;
  const briefingThreadId = generatedThreadId ?? briefing?.thread_id ?? null;
  const briefingContent = briefing?.available ? briefing.content ?? "" : "";
  const briefingCsv = useMemo(
    () => (briefingContent ? extractFirstMarkdownTableCsv(briefingContent) : null),
    [briefingContent]
  );

  const statusItems: Array<{ label: string; tone?: "warn" | "err" | "live" }> = [];
  if (pendingGateCount > 0) {
    statusItems.push({
      label: `${plural(pendingGateCount, "item")} waiting for you`,
      tone: "warn",
    });
  }
  if (activeMissionsCount > 0) {
    statusItems.push({
      label: `${plural(activeMissionsCount, "active mission")}`,
      tone: "live",
    });
  }
  if (openTasksCount > 0) {
    statusItems.push({
      label: `${plural(openTasksCount, "open task")}`,
    });
  }
  if (overdueTasksCount > 0) {
    statusItems.push({
      label: `${overdueTasksCount} overdue`,
      tone: "err",
    });
  }
  if (runsToday > 0) {
    statusItems.push({
      label: `${plural(runsToday, "run")} today`,
    });
  }
  if (statusItems.length === 0) {
    statusItems.push({ label: "All quiet · ready when you are" });
  }

  const handleCopyBriefingRich = async () => {
    if (!briefingContent) return;
    setBriefingMenuOpen(false);
    try {
      await copyRichHtml(markdownToRichHtml(briefingContent), briefingContent);
      emitToast({
        kind: "ok",
        title: "Copied formatted briefing",
        detail: "Ready to paste into Outlook, Teams, or Word",
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Copy failed",
        detail: err instanceof Error ? err.message : undefined,
      });
    }
  };

  const handleDownloadBriefingMd = () => {
    if (!briefingContent) return;
    setBriefingMenuOpen(false);
    downloadTextFile("today-executive-briefing.md", briefingContent, "text/markdown");
    emitToast({ kind: "ok", title: "Downloaded Markdown" });
  };

  const handleDownloadBriefingWord = () => {
    if (!briefingContent) return;
    setBriefingMenuOpen(false);
    downloadTextFile(
      "today-executive-briefing.doc",
      "\ufeff" + markdownToWordDoc(briefingContent, "Today Executive Briefing"),
      "application/msword"
    );
    emitToast({ kind: "ok", title: "Downloaded Word document" });
  };

  const handleDownloadBriefingCsv = () => {
    if (!briefingCsv) return;
    setBriefingMenuOpen(false);
    downloadTextFile("today-executive-briefing.csv", "\ufeff" + briefingCsv, "text/csv");
    emitToast({ kind: "ok", title: "Downloaded CSV table" });
  };

  // Collect only non-empty secondary cards so we never render giant empty placeholder boxes
  const secondaryCards: React.ReactNode[] = [];

  if (deliverablesSlot) {
    secondaryCards.push(<React.Fragment key="deliverables">{deliverablesSlot}</React.Fragment>);
  }

  if (pendingTasks.length > 0) {
    secondaryCards.push(
      <section key="tasks" className="calm-home-card">
        <div className="today-section-head">
          <h2 className="today-section-title">Pending tasks</h2>
          <span className="today-muted">
            {openTasksCount} open
            {overdueTasksCount > 0 ? ` · ${overdueTasksCount} overdue` : ""}
          </span>
        </div>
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
                    {task.project && <span className="today-task-project">{task.project}</span>}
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
      </section>
    );
  }

  if (swarms.length > 0) {
    secondaryCards.push(
      <section key="swarms" className="calm-home-card">
        <div className="today-section-head">
          <h2 className="today-section-title">Active swarms</h2>
          <button type="button" className="today-link" onClick={() => onOpenSwarmBoard()}>
            Board →
          </button>
        </div>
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
      </section>
    );
  }

  if (upcoming.length > 0) {
    secondaryCards.push(
      <section key="upcoming" className="calm-home-card">
        <div className="today-section-head">
          <h2 className="today-section-title">Upcoming schedule</h2>
          <button type="button" className="today-link" onClick={onOpenAutomations}>
            Schedules →
          </button>
        </div>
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
      </section>
    );
  }

  if (wikiPages.length > 0 || uncompiled > 0) {
    secondaryCards.push(
      <section key="knowledge" className="calm-home-card">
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
        {wikiPages.length > 0 && (
          <ul className="today-list">
            {wikiPages.slice(0, 5).map((w) => (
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
    );
  }

  const quietFooterLabel =
    pendingTasks.length === 0 && upcoming.length === 0
      ? "No pending tasks or scheduled runs"
      : pendingTasks.length === 0
        ? "No pending tasks"
        : upcoming.length === 0
          ? "No scheduled runs"
          : null;

  return (
    <div className="today-root">
      <div className="today-scroll">
        <div className="calm-home-inner">
          {/* 1. Calm Centered Greeting FIRST */}
          <header className="calm-home-hero">
            <div className="calm-home-date">{dateLabel}</div>
            <h1 className="calm-home-greeting">{greeting}</h1>
            <div className="calm-home-status-line" aria-label="Live status summary">
              {statusItems.map((item, idx) => (
                <React.Fragment key={item.label}>
                  {idx > 0 && (
                    <span className="calm-home-status-dot" aria-hidden="true">
                      ·
                    </span>
                  )}
                  <span
                    className={`calm-home-status-item ${item.tone ? `tone-${item.tone}` : ""}`}
                  >
                    {item.label}
                  </span>
                </React.Fragment>
              ))}
            </div>
          </header>

          {/* 2. Sleek Inline "Ask or talk to Jarvis..." Bar */}
          <form className="calm-home-prompt-form" onSubmit={(e) => void handlePromptSubmit(e)}>
            <div className="calm-home-prompt-box">
              <input
                type="text"
                className="calm-home-prompt-input"
                value={promptInput}
                onChange={(e) => setPromptInput(e.target.value)}
                placeholder="Ask or talk to Jarvis…"
                aria-label="Ask or talk to Jarvis"
                disabled={submittingPrompt}
              />
              <div className="calm-home-prompt-actions">
                {onToggleVoice && (
                  <button
                    type="button"
                    className={`calm-home-mic-btn ${voiceOpen ? "active" : ""}`}
                    title={voiceOpen ? "Close voice mode" : "Talk to Jarvis"}
                    aria-label={voiceOpen ? "Close voice mode" : "Talk to Jarvis"}
                    aria-pressed={voiceOpen}
                    onClick={onToggleVoice}
                  >
                    <svg
                      width="16"
                      height="16"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.9"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      aria-hidden="true"
                    >
                      <rect x="9" y="2" width="6" height="11" rx="3" />
                      <path d="M5 10a7 7 0 0 0 14 0" />
                      <line x1="12" y1="19" x2="12" y2="22" />
                    </svg>
                  </button>
                )}
                <button
                  type="submit"
                  className="calm-home-send-btn"
                  disabled={!promptInput.trim() || submittingPrompt}
                  title="Send to Jarvis · Main Stream"
                  aria-label="Send to Jarvis"
                >
                  {submittingPrompt ? (
                    <span className="today-spinner" aria-hidden="true" />
                  ) : (
                    <svg
                      width="15"
                      height="15"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="2.2"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      aria-hidden="true"
                    >
                      <line x1="12" y1="19" x2="12" y2="5" />
                      <polyline points="5 12 12 5 19 12" />
                    </svg>
                  )}
                </button>
              </div>
            </div>
          </form>

          {generatedThreadId && (
            <div className="today-banner today-banner-ok" role="status">
              <span>Briefing is being prepared in a new thread.</span>
              <button
                type="button"
                className="today-link"
                onClick={() => onOpenThread(generatedThreadId)}
              >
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
            <div className="today-loading" style={{ justifyContent: "center" }}>
              <span className="today-spinner" aria-hidden="true" /> Loading your day…
            </div>
          ) : (
            <>
              {/* 3. Needs Attention (ONLY when pending approvals or clarifications > 0) */}
              {needsAttention && (
                <section className="calm-home-section calm-home-attention">
                  <h2 className="today-section-title">Needs attention</h2>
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
                          <button
                            type="button"
                            className="btn-secondary btn-xs"
                            onClick={() => onOpenThread(c.thread_id)}
                          >
                            Open thread
                          </button>
                        </div>
                      </li>
                    ))}
                  </ul>
                </section>
              )}

              {/* 4. Active Missions (only if active/paused missions exist) */}
              {activeMissionsSlot}

              {/* 5. Today's Executive Briefing (with compact overflow menu) */}
              {briefing?.available && briefingContent ? (
                <section className="calm-home-card">
                  <div className="today-section-head">
                    <h2 className="today-section-title">Today&rsquo;s briefing</h2>
                    <div className="today-section-tools">
                      {briefing.generated_at && (
                        <span className="today-muted">
                          {formatRelative(briefing.generated_at, now)}
                        </span>
                      )}
                      <div className="calm-overflow-wrap" ref={briefingMenuRef}>
                        <button
                          type="button"
                          className="calm-overflow-btn"
                          aria-label="Briefing actions"
                          aria-haspopup="menu"
                          aria-expanded={briefingMenuOpen}
                          title="Regenerate or export briefing"
                          onClick={() => setBriefingMenuOpen((v) => !v)}
                        >
                          <svg
                            width="15"
                            height="15"
                            viewBox="0 0 24 24"
                            fill="currentColor"
                            aria-hidden="true"
                          >
                            <circle cx="5" cy="12" r="1.8" />
                            <circle cx="12" cy="12" r="1.8" />
                            <circle cx="19" cy="12" r="1.8" />
                          </svg>
                        </button>
                        {briefingMenuOpen && (
                          <div className="calm-overflow-menu" role="menu">
                            <button
                              type="button"
                              role="menuitem"
                              className="calm-overflow-item"
                              disabled={generating}
                              onClick={() => void handleGenerate()}
                            >
                              {generating ? "Regenerating…" : "Regenerate briefing"}
                            </button>
                            {briefingThreadId && (
                              <button
                                type="button"
                                role="menuitem"
                                className="calm-overflow-item"
                                onClick={() => {
                                  setBriefingMenuOpen(false);
                                  onOpenThread(briefingThreadId);
                                }}
                              >
                                Open briefing thread ↗
                              </button>
                            )}
                            <div className="calm-overflow-divider" />
                            <button
                              type="button"
                              role="menuitem"
                              className="calm-overflow-item"
                              onClick={() => void handleCopyBriefingRich()}
                            >
                              <span>Copy Rich HTML</span>
                              <small>Outlook · Teams · Word</small>
                            </button>
                            <button
                              type="button"
                              role="menuitem"
                              className="calm-overflow-item"
                              onClick={handleDownloadBriefingMd}
                            >
                              Download Markdown (.md)
                            </button>
                            <button
                              type="button"
                              role="menuitem"
                              className="calm-overflow-item"
                              onClick={handleDownloadBriefingWord}
                            >
                              Download Word (.doc)
                            </button>
                            {briefingCsv && (
                              <button
                                type="button"
                                role="menuitem"
                                className="calm-overflow-item"
                                onClick={handleDownloadBriefingCsv}
                              >
                                Download Table (.csv)
                              </button>
                            )}
                          </div>
                        )}
                      </div>
                    </div>
                  </div>
                  <div className="today-briefing-body">
                    <MarkdownBody
                      content={briefingContent}
                      onOpenWikiLink={(target) => onOpenMemoryPage(target)}
                    />
                  </div>
                </section>
              ) : (
                <div className="calm-briefing-empty-row">
                  <div className="calm-briefing-empty-copy">
                    <span className="calm-briefing-empty-title">No briefing yet today</span>
                    <span className="calm-briefing-empty-sub">
                      Summarize overnight activity, pending decisions, and upcoming work.
                    </span>
                  </div>
                  <button
                    type="button"
                    className="btn-secondary btn-xs today-btn"
                    disabled={generating}
                    onClick={() => void handleGenerate()}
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
                </div>
              )}

              {/* 6. Adaptive Secondary Cards (Deliverables, Tasks, Swarms, Schedule, Knowledge — ONLY if non-empty) */}
              {secondaryCards.length > 0 && (
                <div
                  className={`calm-home-cards-grid ${secondaryCards.length === 1 ? "is-single" : ""}`}
                >
                  {secondaryCards}
                </div>
              )}

              {/* 7. Overnight & Recent Activity (with clean stripped plain-text preview) */}
              {recentRuns.length > 0 && (
                <section className="calm-home-card">
                  <div className="today-section-head">
                    <h2 className="today-section-title">Overnight &amp; recent activity</h2>
                    <button type="button" className="today-link" onClick={onOpenAutomations}>
                      All automations →
                    </button>
                  </div>
                  <ul className="today-timeline">
                    {recentRuns.slice(0, 8).map((r) => {
                      const cleanSummary = r.summary ? formatCleanActivityPreview(r.summary) : "";
                      return (
                        <li key={r.run_id}>
                          <button
                            type="button"
                            className="today-run"
                            onClick={() => onOpenThread(r.thread_id)}
                          >
                            <span
                              className={`today-dot today-dot-${statusTone(r.status)}`}
                              aria-hidden="true"
                            />
                            <span className="today-run-main">
                              <span className="today-run-head">
                                <span className="today-run-name">{r.agent_name}</span>
                                <span className="today-muted">
                                  {formatRelative(r.finished_at ?? r.started_at, now)}
                                </span>
                              </span>
                              {cleanSummary && (
                                <span className="today-run-summary">{cleanSummary}</span>
                              )}
                            </span>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </section>
              )}

              {/* 8. Quiet Single-Line Footer replacing empty placeholder boxes */}
              <footer className="calm-home-footer">
                {quietFooterLabel && (
                  <>
                    <span>{quietFooterLabel}</span>
                    <span className="calm-home-status-dot" aria-hidden="true">
                      ·
                    </span>
                  </>
                )}
                <button
                  type="button"
                  className="calm-home-footer-btn"
                  onClick={() => onOpenQuickCommand("capture")}
                >
                  + Quick Capture
                </button>
              </footer>
            </>
          )}
        </div>
      </div>
    </div>
  );
};

export default TodayView;
