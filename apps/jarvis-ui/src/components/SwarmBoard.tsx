import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type {
  AddSwarmWorkerRequest,
  AgentSummary,
  CreateSwarmRequest,
  MessageRecord,
  SwarmDetailResponse,
  SwarmMessageRecord,
  SwarmRecord,
  SwarmWorkerRecord,
  SwarmWorkspaceMode,
} from "../types/jarvis";
import { MarkdownBody } from "./MarkdownBody";
import { ToolStepCard } from "./ToolStepCard";
import "./SwarmBoard.css";

export const AssistantHexBadge: React.FC<{ streaming?: boolean }> = ({ streaming = false }) => (
  <span className={`assistant-badge ${streaming ? "streaming" : ""}`} aria-hidden="true">
    <svg width="11" height="11" viewBox="0 0 24 24" fill="none">
      <path
        d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z"
        stroke="currentColor"
        strokeWidth="2"
      />
      <circle cx="12" cy="12" r="3" fill="currentColor" />
    </svg>
  </span>
);

export const ThreadThinkingBlock: React.FC<{
  content: string;
  isStreaming?: boolean;
  hasResponseStarted?: boolean;
}> = ({ content, isStreaming = false, hasResponseStarted = false }) => {
  const [userToggled, setUserToggled] = useState(false);
  const [open, setOpen] = useState(isStreaming && !hasResponseStarted);
  const bodyRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (userToggled) return;
    if (isStreaming && !hasResponseStarted) {
      setOpen(true);
    } else if (hasResponseStarted) {
      setOpen(false);
    }
  }, [isStreaming, hasResponseStarted, userToggled]);

  useEffect(() => {
    if (open && isStreaming && bodyRef.current) {
      bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
    }
  }, [content, open, isStreaming]);

  const trimmed = content.trim();
  if (!trimmed) return null;

  const lineCount = trimmed.split(/\r?\n/).filter((l) => l.trim().length > 0).length;
  const label = isStreaming
    ? "Thinking..."
    : lineCount > 1
      ? `Thought (${lineCount} lines)`
      : "Thought";

  return (
    <div className={`mc-thinking-block ${open ? "is-open" : ""} ${isStreaming ? "is-live" : ""}`}>
      <button
        type="button"
        className="mc-thinking-toggle"
        onClick={() => {
          setUserToggled(true);
          setOpen((prev) => !prev);
        }}
        aria-expanded={open}
      >
        <span className={`mc-tool-batch-chevron ${open ? "open" : ""}`} aria-hidden="true">
          ▸
        </span>
        {isStreaming ? (
          <span className="mc-thinking-dot" aria-hidden="true" />
        ) : (
          <svg
            width="12"
            height="12"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            className="mc-thinking-icon"
          >
            <path d="M9.5 2A2.5 2.5 0 0 1 12 4.5v15a2.5 2.5 0 0 1-4.96.44 2.5 2.5 0 0 1-2.96-3.08 3 3 0 0 1-.34-5.58 2.5 2.5 0 0 1 1.32-4.24 2.5 2.5 0 0 1 1.98-3A2.5 2.5 0 0 1 9.5 2Z" />
            <path d="M14.5 2A2.5 2.5 0 0 0 12 4.5v15a2.5 2.5 0 0 0 4.96.44 2.5 2.5 0 0 0 2.96-3.08 3 3 0 0 0 .34-5.58 2.5 2.5 0 0 0-1.32-4.24 2.5 2.5 0 0 0-1.98-3A2.5 2.5 0 0 0 14.5 2Z" />
          </svg>
        )}
        <span className="mc-thinking-label">{label}</span>
      </button>
      {open && (
        <div ref={bodyRef} className="mc-thinking-body">
          <MarkdownBody content={trimmed} />
        </div>
      )}
    </div>
  );
};

export const CollapsiblePromptBubble: React.FC<{
  content: string;
  timestamp?: string;
  collapseThreshold?: number;
}> = ({ content, timestamp, collapseThreshold = 320 }) => {
  const [expanded, setExpanded] = useState(false);
  const isLong = content.length > collapseThreshold;
  const visibleText =
    expanded || !isLong ? content : `${content.slice(0, collapseThreshold).trimEnd()}…`;

  const timeLabel = useMemo(() => {
    if (!timestamp) return "";
    const ts = Date.parse(timestamp);
    if (Number.isNaN(ts)) return "";
    return new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }, [timestamp]);

  return (
    <div className="mc-user-turn">
      <div className="mc-user-bubble">
        <div className="msg-user-text">{visibleText}</div>
        {isLong && (
          <button
            type="button"
            className="thread-prompt-toggle"
            onClick={() => setExpanded((v) => !v)}
          >
            {expanded ? "Show less" : `Show full prompt (${content.length} chars)`}
          </button>
        )}
      </div>
      {timeLabel && <span className="mc-turn-time">{timeLabel}</span>}
    </div>
  );
};

type WorkerStreamSegment =
  | { kind: "message"; message: MessageRecord }
  | { kind: "tool-group"; id: string; tools: MessageRecord[] };

function isTaskCompleteToolMsg(m: MessageRecord): boolean {
  if (m.role !== "tool") return false;
  const name = (m.tool_name || "").replace(/^tool\./, "").toLowerCase();
  return name === "task_complete";
}

function groupWorkerMessages(messages: MessageRecord[]): WorkerStreamSegment[] {
  const segments: WorkerStreamSegment[] = [];
  let i = 0;
  while (i < messages.length) {
    const cur = messages[i];
    if (cur.role !== "tool") {
      segments.push({ kind: "message", message: cur });
      i += 1;
      continue;
    }
    if (isTaskCompleteToolMsg(cur)) {
      const tcText = cur.content.trim();
      let hasFollowupAssistant = false;
      for (let k = i + 1; k < messages.length; k += 1) {
        if (messages[k].role === "user") break;
        if (messages[k].role === "assistant" && messages[k].content.trim().length > 0) {
          hasFollowupAssistant = true;
          break;
        }
      }
      if (tcText && !hasFollowupAssistant) {
        segments.push({ kind: "message", message: { ...cur, role: "assistant" } });
      }
      i += 1;
      continue;
    }
    const group: MessageRecord[] = [cur];
    let j = i + 1;
    while (
      j < messages.length &&
      messages[j].role === "tool" &&
      !isTaskCompleteToolMsg(messages[j])
    ) {
      group.push(messages[j]);
      j += 1;
    }
    if (group.length === 1) {
      segments.push({ kind: "message", message: cur });
    } else {
      segments.push({ kind: "tool-group", id: `wtg-${group[0].id}`, tools: group });
    }
    i = j;
  }
  return segments;
}

const WorkerToolBatch: React.FC<{ tools: MessageRecord[] }> = ({ tools }) => {
  const [open, setOpen] = useState(false);

  const previewNames = useMemo(() => {
    const names: string[] = [];
    for (const t of tools) {
      const n = (t.tool_name || "tool").replace(/^tool\./, "");
      if (!names.includes(n)) names.push(n);
    }
    return names.length <= 3
      ? names.join(", ")
      : `${names.slice(0, 3).join(", ")} +${names.length - 3}`;
  }, [tools]);

  return (
    <div className={`mc-tool-batch ${open ? "is-open" : ""}`}>
      <button
        type="button"
        className="mc-tool-batch-head"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
      >
        <span className={`mc-tool-batch-chevron ${open ? "open" : ""}`} aria-hidden="true">
          ▸
        </span>
        <span className="mc-tool-batch-count">
          Used {tools.length} tool {tools.length === 1 ? "step" : "steps"}
        </span>
        <span className="mc-tool-batch-names truncate">{previewNames}</span>
      </button>
      {open && (
        <div className="mc-tool-batch-body">
          {tools.map((m) => (
            <ToolStepCard key={m.id} message={m} />
          ))}
        </div>
      )}
    </div>
  );
};

export interface SwarmBoardProps {
  agents: AgentSummary[];
  availableModels?: string[];
  defaultWorkingDirectory?: string;
  swarmRevision?: number;
  initialSwarmId?: string | null;
  selectionNonce?: number;
  onOpenThread: (threadId: string) => void;
  onSwarmsLoaded?: (swarms: SwarmRecord[]) => void;
}

interface WorkerDraft {
  key: string;
  roster_name: string;
  agent_id: string;
  role: string;
  model: string;
  workspace_mode: SwarmWorkspaceMode;
  brief: string;
}

const SWARM_PRESETS = [
  {
    label: "Audit & Unit Tests",
    title: "Auth Audit & Test Hardening",
    goal: "Audit the authentication module for security edge cases, write comprehensive unit tests, and update developer docs.",
  },
  {
    label: "Feature + Verification",
    title: "End-to-End Feature Delivery",
    goal: "Design and implement the requested feature across backend and UI, then run full lint, build, and integration checks.",
  },
  {
    label: "Refactor & Benchmark",
    title: "Codebase Cleanup & Perf Pass",
    goal: "Identify hotspots, refactor duplicated logic cleanly, and verify no regressions across the test suite.",
  },
];

function sanitizeRosterName(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/^@+/, "")
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 24);
}

function formatClockTime(iso: string): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  return new Date(ts).toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function normalizeSwarmStatus(status: string): "active" | "paused" | "completed" | "failed" {
  const s = status.toLowerCase();
  if (s === "paused") return "paused";
  if (s === "completed") return "completed";
  if (s === "failed") return "failed";
  return "active";
}

function normalizeWorkerStatus(
  status: string
): "working" | "waiting" | "done" | "error" | "stopped" {
  const s = status.toLowerCase();
  if (s === "working") return "working";
  if (s === "done") return "done";
  if (s === "error") return "error";
  if (s === "stopped") return "stopped";
  return "waiting";
}

function extractMentions(msg: SwarmMessageRecord): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const m of msg.mentions ?? []) {
    const clean = m.replace(/^@/, "").trim();
    if (clean && !seen.has(clean.toLowerCase())) {
      seen.add(clean.toLowerCase());
      out.push(clean);
    }
  }
  const re = /(^|[\s(])@([a-zA-Z0-9_-]{1,32})\b/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(msg.content)) !== null) {
    const clean = match[2];
    if (clean && !seen.has(clean.toLowerCase())) {
      seen.add(clean.toLowerCase());
      out.push(clean);
    }
  }
  return out;
}

function formatKindLabel(kind: string): string {
  const k = kind.toLowerCase();
  if (k === "user_steer") return "steer";
  if (k === "brief") return "brief";
  if (k === "done") return "done";
  if (k === "review") return "review";
  return "update";
}

function createEmptyDraft(index: number): WorkerDraft {
  const suggestions = ["backend", "frontend", "verifier", "researcher", "docs"];
  return {
    key: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    roster_name: suggestions[index % suggestions.length] ?? `worker-${index + 1}`,
    agent_id: "jarvis",
    role: index === 0 ? "Implementer" : index === 1 ? "Verifier" : "Specialist",
    model: "",
    workspace_mode: "inherit",
    brief: "",
  };
}

export const SwarmBoard: React.FC<SwarmBoardProps> = ({
  agents,
  availableModels = [],
  defaultWorkingDirectory = "",
  swarmRevision = 0,
  initialSwarmId = null,
  selectionNonce = 0,
  onOpenThread,
  onSwarmsLoaded,
}) => {
  const [swarms, setSwarms] = useState<SwarmRecord[]>([]);
  const [selectedSwarmId, setSelectedSwarmId] = useState<string | null>(initialSwarmId ?? null);
  const initialSwarmIdRef = useRef<string | null>(initialSwarmId ?? null);
  initialSwarmIdRef.current = initialSwarmId ?? null;
  const [detail, setDetail] = useState<SwarmDetailResponse | null>(null);
  const [loadingList, setLoadingList] = useState(true);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Worker inspector state
  const [selectedWorkerId, setSelectedWorkerId] = useState<string | null>(null);
  const [inspectorMessages, setInspectorMessages] = useState<MessageRecord[]>([]);
  const [inspectorLoading, setInspectorLoading] = useState(false);
  const [workerSteerText, setWorkerSteerText] = useState("");
  const [sendingWorkerSteer, setSendingWorkerSteer] = useState(false);
  const [copiedInspectorMsgId, setCopiedInspectorMsgId] = useState<string | null>(null);
  const inspectorFeedRef = useRef<HTMLDivElement | null>(null);
  const prevInspectorCountRef = useRef(0);

  // Topbar actions
  const [updatingStatus, setUpdatingStatus] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [stoppingWorkerId, setStoppingWorkerId] = useState<string | null>(null);

  // Shared board composer
  const [composerText, setComposerText] = useState("");
  const [sendingMsg, setSendingMsg] = useState(false);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const feedRef = useRef<HTMLDivElement | null>(null);
  const [showJumpLatest, setShowJumpLatest] = useState(false);
  const prevMsgCountRef = useRef(0);

  // Inline "+ Add Worker" form in Roster
  const [addWorkerOpen, setAddWorkerOpen] = useState(false);
  const [newWorkerName, setNewWorkerName] = useState("");
  const [newWorkerAgentId, setNewWorkerAgentId] = useState("jarvis");
  const [newWorkerRole, setNewWorkerRole] = useState("");
  const [newWorkerModel, setNewWorkerModel] = useState("");
  const [newWorkerWorkspaceMode, setNewWorkerWorkspaceMode] =
    useState<SwarmWorkspaceMode>("inherit");
  const [newWorkerBrief, setNewWorkerBrief] = useState("");
  const [addingWorker, setAddingWorker] = useState(false);

  // Launch New Swarm modal
  const [launchOpen, setLaunchOpen] = useState(false);
  const [launchGoal, setLaunchGoal] = useState("");
  const [launchTitle, setLaunchTitle] = useState("");
  const [launchWorkDir, setLaunchWorkDir] = useState(defaultWorkingDirectory);
  const [launchAutoPlan, setLaunchAutoPlan] = useState(true);
  const [launchWorkers, setLaunchWorkers] = useState<WorkerDraft[]>([]);
  const [launching, setLaunching] = useState(false);
  const [pickingDir, setPickingDir] = useState(false);

  // Keep default working directory synced when modal opens
  useEffect(() => {
    if (!launchWorkDir && defaultWorkingDirectory) {
      setLaunchWorkDir(defaultWorkingDirectory);
    }
  }, [defaultWorkingDirectory, launchWorkDir]);

  // Agent options (always include jarvis first + Studio agents deduplicated)
  const agentOptions = useMemo(() => {
    const out: Array<{ id: string; label: string }> = [
      { id: "jarvis", label: "Jarvis (Default)" },
    ];
    const seen = new Set(["jarvis"]);
    for (const a of agents) {
      if (!seen.has(a.id)) {
        seen.add(a.id);
        out.push({ id: a.id, label: a.name ? `${a.name} (${a.id})` : a.id });
      }
    }
    return out;
  }, [agents]);

  const activeSwarm = detail?.swarm ?? null;
  const messages = useMemo(
    () => (detail?.messages ?? []).slice().sort((a, b) => a.seq - b.seq),
    [detail?.messages]
  );

  const selectedWorker = useMemo<SwarmWorkerRecord | null>(() => {
    if (!selectedWorkerId || !activeSwarm) return null;
    return activeSwarm.workers.find((w) => w.id === selectedWorkerId) ?? null;
  }, [selectedWorkerId, activeSwarm]);

  // Clear selected worker if it no longer exists in the active swarm
  useEffect(() => {
    if (selectedWorkerId && activeSwarm && !activeSwarm.workers.some((w) => w.id === selectedWorkerId)) {
      setSelectedWorkerId(null);
      setInspectorMessages([]);
    }
  }, [selectedWorkerId, activeSwarm]);

  const refreshSwarmsList = useCallback(
    async (silent = false) => {
      if (!silent) setLoadingList(true);
      try {
        const list = await jarvisClient.listSwarms();
        setSwarms(list);
        onSwarmsLoaded?.(list);
        setSelectedSwarmId((prev) => {
          if (prev && list.some((s) => s.id === prev)) return prev;
          const requestedId = initialSwarmIdRef.current;
          if (requestedId && list.some((s) => s.id === requestedId)) return requestedId;
          const firstActive = list.find((s) => normalizeSwarmStatus(s.status) === "active");
          return firstActive?.id ?? list[0]?.id ?? null;
        });
      } catch (err) {
        if (!silent) {
          setError(err instanceof Error ? err.message : "Failed to load swarms");
        }
      } finally {
        if (!silent) setLoadingList(false);
      }
    },
    [onSwarmsLoaded]
  );

  const refreshActiveSwarm = useCallback(
    async (swarmId: string, silent = false) => {
      if (!silent) setLoadingDetail(true);
      try {
        const resp = await jarvisClient.getSwarm(swarmId);
        setDetail(resp);
        setSwarms((prev) => {
          const exists = prev.some((s) => s.id === resp.swarm.id);
          const next = exists
            ? prev.map((s) => (s.id === resp.swarm.id ? resp.swarm : s))
            : [resp.swarm, ...prev];
          onSwarmsLoaded?.(next);
          return next;
        });
        setError(null);
      } catch (err) {
        if (!silent) {
          setError(err instanceof Error ? err.message : "Failed to load swarm details");
        }
      } finally {
        if (!silent) setLoadingDetail(false);
      }
    },
    [onSwarmsLoaded]
  );

  const refreshInspector = useCallback(async (threadId: string, silent = false) => {
    if (!silent) setInspectorLoading(true);
    try {
      const msgs = await jarvisClient.listMessages(threadId);
      setInspectorMessages(msgs);
    } catch {
      // Keep previous messages on transient error
    } finally {
      if (!silent) setInspectorLoading(false);
    }
  }, []);

  // Sync selection whenever caller requests a specific swarm ID
  useEffect(() => {
    if (!initialSwarmId) return;
    setSelectedSwarmId(initialSwarmId);
    setSelectedWorkerId(null);
    setConfirmDelete(false);
  }, [initialSwarmId, selectionNonce]);

  // Initial load + refresh on WebSocket swarmRevision changes
  useEffect(() => {
    void refreshSwarmsList(swarmRevision > 0);
  }, [refreshSwarmsList, swarmRevision]);

  // Load detail when selectedSwarmId, selectionNonce, or swarmRevision changes
  useEffect(() => {
    if (!selectedSwarmId) {
      setDetail(null);
      setSelectedWorkerId(null);
      setInspectorMessages([]);
      return;
    }
    setConfirmDelete(false);
    void refreshActiveSwarm(selectedSwarmId, detail?.swarm.id === selectedSwarmId);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedSwarmId, selectionNonce, swarmRevision, refreshActiveSwarm]);

  // Load inspector messages when selected worker changes or swarmRevision ticks
  useEffect(() => {
    if (!selectedWorker?.thread_id) {
      setInspectorMessages([]);
      return;
    }
    void refreshInspector(selectedWorker.thread_id, inspectorMessages.length > 0);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedWorker?.thread_id, swarmRevision, refreshInspector]);

  // Reset Quick Steer draft and scroll tracking when switching worker
  useEffect(() => {
    setWorkerSteerText("");
    prevInspectorCountRef.current = 0;
  }, [selectedWorkerId]);

  // Auto-scroll worker inspector thread stream when new messages arrive
  useEffect(() => {
    const el = inspectorFeedRef.current;
    if (!el) return;
    const prevCount = prevInspectorCountRef.current;
    prevInspectorCountRef.current = inspectorMessages.length;
    if (inspectorMessages.length > prevCount) {
      const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
      if (prevCount === 0 || dist < 120) {
        el.scrollTo({ top: el.scrollHeight, behavior: prevCount === 0 ? "auto" : "smooth" });
      }
    }
  }, [inspectorMessages.length, selectedWorkerId]);

  const inspectorSegments = useMemo(
    () => groupWorkerMessages(inspectorMessages.slice(-40)),
    [inspectorMessages]
  );

  // Gentle 2.5s polling ONLY while active swarm has at least one worker in "working" status
  const hasWorkingWorker = useMemo(
    () => Boolean(activeSwarm?.workers.some((w) => normalizeWorkerStatus(w.status) === "working")),
    [activeSwarm]
  );

  useEffect(() => {
    if (!selectedSwarmId || !hasWorkingWorker) return;
    const id = window.setInterval(() => {
      void refreshActiveSwarm(selectedSwarmId, true);
      if (selectedWorker?.thread_id) {
        void refreshInspector(selectedWorker.thread_id, true);
      }
    }, 2500);
    return () => window.clearInterval(id);
  }, [selectedSwarmId, hasWorkingWorker, selectedWorker?.thread_id, refreshActiveSwarm, refreshInspector]);

  // Auto-scroll message feed when new messages arrive if near bottom
  useEffect(() => {
    const el = feedRef.current;
    if (!el) return;
    const prevCount = prevMsgCountRef.current;
    prevMsgCountRef.current = messages.length;
    if (messages.length > prevCount) {
      const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
      if (prevCount === 0 || distanceFromBottom < 120) {
        el.scrollTo({ top: el.scrollHeight, behavior: prevCount === 0 ? "auto" : "smooth" });
        setShowJumpLatest(false);
      } else {
        setShowJumpLatest(true);
      }
    }
  }, [messages.length, selectedSwarmId]);

  // Reset scroll tracking when switching swarms
  useEffect(() => {
    prevMsgCountRef.current = 0;
    setShowJumpLatest(false);
  }, [selectedSwarmId]);

  // Close Launch modal on Escape
  useEffect(() => {
    if (!launchOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !launching) setLaunchOpen(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [launchOpen, launching]);

  // KPI metrics for active swarm
  const kpis = useMemo(() => {
    const workers = activeSwarm?.workers ?? [];
    let working = 0;
    let waiting = 0;
    let done = 0;
    let worktrees = 0;
    for (const w of workers) {
      const st = normalizeWorkerStatus(w.status);
      if (st === "working") working += 1;
      else if (st === "waiting") waiting += 1;
      else if (st === "done") done += 1;
      if (w.workspace_mode === "worktree") worktrees += 1;
    }
    return {
      working,
      waiting,
      done,
      messages: Math.max(messages.length, activeSwarm?.message_count ?? 0),
      worktrees,
    };
  }, [activeSwarm, messages.length]);

  const insertMentionIntoComposer = useCallback((target: string) => {
    const tag = `@${target.replace(/^@/, "")} `;
    setComposerText((prev) => {
      if (!prev.trim()) return tag;
      if (prev.endsWith(" ") || prev.endsWith("\n")) return `${prev}${tag}`;
      return `${prev} ${tag}`;
    });
    window.requestAnimationFrame(() => {
      composerRef.current?.focus();
    });
  }, []);

  const handleOpenLaunchModal = (preset?: (typeof SWARM_PRESETS)[number]) => {
    setLaunchGoal(preset?.goal ?? "");
    setLaunchTitle(preset?.title ?? "");
    setLaunchWorkDir(defaultWorkingDirectory || launchWorkDir || "");
    setLaunchAutoPlan(true);
    setLaunchWorkers([]);
    setError(null);
    setLaunchOpen(true);
  };

  const handlePickLaunchDir = async () => {
    setPickingDir(true);
    try {
      const res = await jarvisClient.pickWorkspaceFolder(
        launchWorkDir || defaultWorkingDirectory || undefined,
        "Select Swarm Working Directory"
      );
      if (!res.canceled && res.path) {
        setLaunchWorkDir(res.path);
      }
    } catch {
      // Ignore picker unavailability in browser-only environments
    } finally {
      setPickingDir(false);
    }
  };

  const handleAddDraftWorker = () => {
    setLaunchWorkers((prev) => {
      const next = [...prev, createEmptyDraft(prev.length)];
      if (prev.length === 0) {
        // When user starts manually pre-configuring workers, let them opt into auto-plan explicitly
        setLaunchAutoPlan(false);
      }
      return next;
    });
  };

  const handleUpdateDraftWorker = (key: string, patch: Partial<WorkerDraft>) => {
    setLaunchWorkers((prev) => prev.map((w) => (w.key === key ? { ...w, ...patch } : w)));
  };

  const handleRemoveDraftWorker = (key: string) => {
    setLaunchWorkers((prev) => {
      const next = prev.filter((w) => w.key !== key);
      if (next.length === 0) setLaunchAutoPlan(true);
      return next;
    });
  };

  const handleLaunchSwarm = async (e: React.FormEvent) => {
    e.preventDefault();
    const goal = launchGoal.trim();
    if (!goal || launching) return;

    const preparedWorkers: AddSwarmWorkerRequest[] = [];
    for (const draft of launchWorkers) {
      const cleanName = sanitizeRosterName(draft.roster_name);
      if (!cleanName) continue;
      preparedWorkers.push({
        roster_name: cleanName,
        agent_id: draft.agent_id || "jarvis",
        role: draft.role.trim() || undefined,
        model: draft.model.trim() || undefined,
        workspace_mode: draft.workspace_mode,
        brief: draft.brief.trim() || undefined,
      });
    }

    const payload: CreateSwarmRequest = {
      title: launchTitle.trim() || undefined,
      goal,
      working_directory: launchWorkDir.trim() || undefined,
      workers: preparedWorkers.length > 0 ? preparedWorkers : undefined,
      auto_start_coordinator: launchAutoPlan,
    };

    setLaunching(true);
    setError(null);
    try {
      const created = await jarvisClient.createSwarm(payload);
      setDetail(created);
      setSelectedSwarmId(created.swarm.id);
      setSelectedWorkerId(null);
      setInspectorMessages([]);
      setSwarms((prev) => {
        const next = [created.swarm, ...prev.filter((s) => s.id !== created.swarm.id)];
        onSwarmsLoaded?.(next);
        return next;
      });
      setLaunchOpen(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to launch swarm");
    } finally {
      setLaunching(false);
    }
  };

  const handleUpdateSwarmStatus = async (nextStatus: "active" | "paused" | "completed") => {
    if (!activeSwarm || updatingStatus) return;
    setUpdatingStatus(true);
    setError(null);
    try {
      const updated = await jarvisClient.updateSwarmStatus(activeSwarm.id, nextStatus);
      setDetail((prev) => (prev ? { ...prev, swarm: updated } : prev));
      setSwarms((prev) => {
        const next = prev.map((s) => (s.id === updated.id ? updated : s));
        onSwarmsLoaded?.(next);
        return next;
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update swarm status");
    } finally {
      setUpdatingStatus(false);
    }
  };

  const handleDeleteSwarm = async () => {
    if (!activeSwarm || deleting) return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      return;
    }
    setDeleting(true);
    setError(null);
    try {
      const removedId = activeSwarm.id;
      await jarvisClient.deleteSwarm(removedId);
      setConfirmDelete(false);
      setSelectedWorkerId(null);
      setInspectorMessages([]);
      setSwarms((prev) => {
        const next = prev.filter((s) => s.id !== removedId);
        onSwarmsLoaded?.(next);
        const nextSelected = next[0]?.id ?? null;
        setSelectedSwarmId(nextSelected);
        if (!nextSelected) setDetail(null);
        return next;
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete swarm");
    } finally {
      setDeleting(false);
    }
  };

  const handleStopWorker = async (worker: SwarmWorkerRecord) => {
    if (!activeSwarm || stoppingWorkerId) return;
    setStoppingWorkerId(worker.id);
    setError(null);
    try {
      await jarvisClient.stopSwarmWorker(activeSwarm.id, worker.id);
      await refreshActiveSwarm(activeSwarm.id, true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to stop worker");
    } finally {
      setStoppingWorkerId(null);
    }
  };

  const handleAddWorkerSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeSwarm || addingWorker) return;
    const cleanName = sanitizeRosterName(newWorkerName);
    if (!cleanName) {
      setError("Worker roster name is required (letters, numbers, hyphens, underscores).");
      return;
    }
    setAddingWorker(true);
    setError(null);
    try {
      const created = await jarvisClient.addSwarmWorker(activeSwarm.id, {
        roster_name: cleanName,
        agent_id: newWorkerAgentId || "jarvis",
        role: newWorkerRole.trim() || undefined,
        model: newWorkerModel.trim() || undefined,
        workspace_mode: newWorkerWorkspaceMode,
        brief: newWorkerBrief.trim() || undefined,
      });
      setNewWorkerName("");
      setNewWorkerRole("");
      setNewWorkerModel("");
      setNewWorkerWorkspaceMode("inherit");
      setNewWorkerBrief("");
      setAddWorkerOpen(false);
      await refreshActiveSwarm(activeSwarm.id, true);
      setSelectedWorkerId(created.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to add worker");
    } finally {
      setAddingWorker(false);
    }
  };

  const handlePostSteerMessage = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (!activeSwarm || sendingMsg) return;
    const content = composerText.trim();
    if (!content) return;
    setSendingMsg(true);
    setError(null);
    try {
      const posted = await jarvisClient.postSwarmMessage(activeSwarm.id, {
        sender: "user",
        content,
        kind: "user_steer",
      });
      setComposerText("");
      setDetail((prev) => {
        if (!prev || prev.swarm.id !== activeSwarm.id) return prev;
        const already = prev.messages.some((m) => m.id === posted.id);
        const nextMsgs = already ? prev.messages : [...prev.messages, posted];
        return {
          swarm: { ...prev.swarm, message_count: Math.max(prev.swarm.message_count + 1, nextMsgs.length) },
          messages: nextMsgs,
        };
      });
      // Refresh shortly to pick up woken worker status transitions
      void refreshActiveSwarm(activeSwarm.id, true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to post message");
    } finally {
      setSendingMsg(false);
    }
  };

  const handleComposerKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void handlePostSteerMessage();
    }
  };

  const handleQuickSteerWorker = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (!activeSwarm || !selectedWorker || sendingWorkerSteer) return;
    const raw = workerSteerText.trim();
    if (!raw) return;
    const mentionTag = `@${selectedWorker.roster_name}`;
    const alreadyMentions =
      raw.toLowerCase().startsWith(mentionTag.toLowerCase()) ||
      raw.toLowerCase().startsWith("@all");
    const content = alreadyMentions ? raw : `${mentionTag} ${raw}`;

    setSendingWorkerSteer(true);
    setError(null);
    try {
      const posted = await jarvisClient.postSwarmMessage(activeSwarm.id, {
        sender: "user",
        content,
        kind: "user_steer",
      });
      setWorkerSteerText("");
      setDetail((prev) => {
        if (!prev || prev.swarm.id !== activeSwarm.id) return prev;
        const already = prev.messages.some((m) => m.id === posted.id);
        const nextMsgs = already ? prev.messages : [...prev.messages, posted];
        return {
          swarm: {
            ...prev.swarm,
            message_count: Math.max(prev.swarm.message_count + 1, nextMsgs.length),
          },
          messages: nextMsgs,
        };
      });
      void refreshActiveSwarm(activeSwarm.id, true);
      window.setTimeout(() => {
        void refreshInspector(selectedWorker.thread_id, true);
      }, 350);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to message worker");
    } finally {
      setSendingWorkerSteer(false);
    }
  };

  const handleCopyInspectorMsg = async (msgId: string, text: string) => {
    try {
      await navigator.clipboard?.writeText(text);
      setCopiedInspectorMsgId(msgId);
      window.setTimeout(() => {
        setCopiedInspectorMsgId((prev) => (prev === msgId ? null : prev));
      }, 1400);
    } catch {
      // Clipboard unavailable
    }
  };

  const handleMentionClick = (mention: string) => {
    const clean = mention.replace(/^@/, "").toLowerCase();
    const matched = activeSwarm?.workers.find((w) => w.roster_name.toLowerCase() === clean);
    if (matched) {
      setSelectedWorkerId(matched.id);
    } else {
      insertMentionIntoComposer(mention);
    }
  };

  const activeSwarmNormStatus = activeSwarm ? normalizeSwarmStatus(activeSwarm.status) : "active";

  return (
    <div className="swarm-board">
      {/* Top Bar: Swarm selector + New Swarm + Status Controls */}
      <div className="swarm-topbar">
        <div className="swarm-selector-group">
          {swarms.length > 0 && (
            <div className="swarm-select-wrap">
              <span
                className={`swarm-dot swarm-select-dot status-${activeSwarmNormStatus}`}
                aria-hidden="true"
              />
              <select
                className="swarm-select"
                value={selectedSwarmId ?? ""}
                onChange={(e) => {
                  setSelectedSwarmId(e.target.value || null);
                  setSelectedWorkerId(null);
                  setConfirmDelete(false);
                }}
                aria-label="Select swarm"
              >
                {swarms.map((sw) => (
                  <option key={sw.id} value={sw.id}>
                    {sw.title} ({sw.workers.length}w · {normalizeSwarmStatus(sw.status)})
                  </option>
                ))}
              </select>
              <span className="swarm-select-caret" aria-hidden="true">
                ▾
              </span>
            </div>
          )}

          <button
            type="button"
            className="btn-primary btn-xs-pad"
            onClick={() => handleOpenLaunchModal()}
          >
            + New Swarm
          </button>
        </div>

        {activeSwarm && (
          <div className="swarm-actions-group">
            {activeSwarmNormStatus === "active" && (
              <button
                type="button"
                className="btn-secondary-sm"
                disabled={updatingStatus}
                onClick={() => void handleUpdateSwarmStatus("paused")}
              >
                Pause
              </button>
            )}
            {(activeSwarmNormStatus === "paused" || activeSwarmNormStatus === "completed") && (
              <button
                type="button"
                className="btn-secondary-sm"
                disabled={updatingStatus}
                onClick={() => void handleUpdateSwarmStatus("active")}
              >
                Resume
              </button>
            )}
            {activeSwarmNormStatus !== "completed" && (
              <button
                type="button"
                className="btn-secondary-sm"
                disabled={updatingStatus}
                onClick={() => void handleUpdateSwarmStatus("completed")}
              >
                Complete
              </button>
            )}
            {confirmDelete ? (
              <>
                <button
                  type="button"
                  className="btn-stop btn-xs"
                  disabled={deleting}
                  onClick={() => void handleDeleteSwarm()}
                >
                  {deleting ? "Deleting…" : "Confirm Delete"}
                </button>
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  disabled={deleting}
                  onClick={() => setConfirmDelete(false)}
                >
                  Cancel
                </button>
              </>
            ) : (
              <button
                type="button"
                className="btn-danger-ghost btn-xs"
                onClick={() => setConfirmDelete(true)}
              >
                Delete
              </button>
            )}
          </div>
        )}
      </div>

      {/* KPI Strip */}
      {activeSwarm && (
        <div className="swarm-kpi-strip">
          <div className={`swarm-kpi ${kpis.working > 0 ? "is-working" : ""}`}>
            <span className="swarm-kpi-val">{kpis.working}</span>
            <span className="swarm-kpi-label">Active Workers</span>
          </div>
          <div className="swarm-kpi">
            <span className="swarm-kpi-val">{kpis.waiting}</span>
            <span className="swarm-kpi-label">Waiting</span>
          </div>
          <div className={`swarm-kpi ${kpis.done > 0 ? "is-done" : ""}`}>
            <span className="swarm-kpi-val">{kpis.done}</span>
            <span className="swarm-kpi-label">Done</span>
          </div>
          <div className="swarm-kpi">
            <span className="swarm-kpi-val">{kpis.messages}</span>
            <span className="swarm-kpi-label">Messages</span>
          </div>
          <div className={`swarm-kpi ${kpis.worktrees > 0 ? "is-worktree" : ""}`}>
            <span className="swarm-kpi-val">{kpis.worktrees}</span>
            <span className="swarm-kpi-label">Worktrees</span>
          </div>
        </div>
      )}

      {error && (
        <div className="swarm-error-banner" role="alert">
          <span>{error}</span>
          <button
            type="button"
            className="btn-ghost btn-xs"
            onClick={() => setError(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      {/* Main Content */}
      {loadingList && swarms.length === 0 ? (
        <div className="swarm-empty-hero">
          <p className="muted">Loading swarms…</p>
        </div>
      ) : !activeSwarm ? (
        <div className="swarm-empty-hero">
          <div className="swarm-empty-icon" aria-hidden="true">
            <svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
              <circle cx="12" cy="5" r="2.5" />
              <circle cx="5" cy="18" r="2.5" />
              <circle cx="19" cy="18" r="2.5" />
              <path d="M10.7 7.2L6.3 15.8M13.3 7.2l4.4 8.6M7.5 18h9" strokeLinecap="round" />
            </svg>
          </div>
          <h3 className="swarm-empty-title">Launch a Multi-Agent Swarm</h3>
          <p className="swarm-empty-sub">
            Coordinate specialist agents on a shared mission board with live{" "}
            <code>@mention</code> steering, isolated git worktrees, and real-time worker
            inspection.
          </p>
          <button
            type="button"
            className="btn-primary"
            onClick={() => handleOpenLaunchModal()}
          >
            + Launch Your First Swarm
          </button>
          <div className="swarm-presets-row">
            {SWARM_PRESETS.map((preset) => (
              <button
                key={preset.label}
                type="button"
                className="swarm-preset-btn"
                onClick={() => handleOpenLaunchModal(preset)}
              >
                {preset.label} →
              </button>
            ))}
          </div>
        </div>
      ) : (
        <div className={`swarm-grid ${selectedWorker ? "has-inspector" : ""}`}>
          {/* LEFT PANE: Roster */}
          <section className="swarm-pane swarm-roster-pane" aria-label="Swarm Roster">
            <div className="swarm-pane-head">
              <span className="swarm-pane-title">
                Roster
                <span className="swarm-pane-count">{activeSwarm.workers.length + 1}</span>
              </span>
              <span className={`swarm-status-pill status-${activeSwarmNormStatus}`}>
                <span className={`swarm-dot status-${activeSwarmNormStatus}`} />
                {activeSwarmNormStatus}
              </span>
            </div>

            <div className="swarm-roster-scroll">
              {/* Coordinator Card */}
              <div className="swarm-coordinator-card">
                <div className="swarm-worker-top">
                  <div className="swarm-worker-name-row">
                    <span className={`swarm-dot status-${activeSwarmNormStatus}`} />
                    <span className="swarm-roster-badge is-coordinator">@coordinator</span>
                  </div>
                  <span className="swarm-chip chip-agent">lead</span>
                </div>
                <div className="swarm-worker-role">
                  Plans slices, delegates briefs, and synthesizes results across the roster.
                </div>
                <div className="swarm-worker-actions">
                  <button
                    type="button"
                    className="swarm-mini-btn is-ping"
                    onClick={() => insertMentionIntoComposer("coordinator")}
                  >
                    Ping @coordinator
                  </button>
                  {activeSwarm.coordinator_thread_id && (
                    <button
                      type="button"
                      className="swarm-mini-btn"
                      onClick={() => onOpenThread(activeSwarm.coordinator_thread_id!)}
                    >
                      Open Thread
                    </button>
                  )}
                </div>
              </div>

              {/* Worker Cards */}
              {activeSwarm.workers.map((worker) => {
                const wStatus = normalizeWorkerStatus(worker.status);
                const isSelected = selectedWorker?.id === worker.id;
                const isWorktree = worker.workspace_mode === "worktree";

                return (
                  <div
                    key={worker.id}
                    role="button"
                    tabIndex={0}
                    className={`swarm-worker-card status-${wStatus} ${isSelected ? "selected" : ""}`}
                    onClick={() =>
                      setSelectedWorkerId((prev) => (prev === worker.id ? null : worker.id))
                    }
                    onKeyDown={(e) => {
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        setSelectedWorkerId((prev) => (prev === worker.id ? null : worker.id));
                      }
                    }}
                  >
                    <div className="swarm-worker-top">
                      <div className="swarm-worker-name-row">
                        <span className={`swarm-dot status-${wStatus}`} />
                        <span className="swarm-roster-badge">@{worker.roster_name}</span>
                      </div>
                      <span className={`swarm-worker-status-text status-${wStatus}`}>
                        {wStatus}
                      </span>
                    </div>

                    {worker.role && <div className="swarm-worker-role">{worker.role}</div>}

                    <div className="swarm-worker-chips">
                      <span className="swarm-chip chip-agent" title={`Agent: ${worker.agent_id}`}>
                        {worker.agent_id}
                      </span>
                      {worker.model && (
                        <span className="swarm-chip chip-model" title={`Model: ${worker.model}`}>
                          {worker.model}
                        </span>
                      )}
                      {isWorktree && (
                        <span
                          className="swarm-chip chip-worktree"
                          title={worker.worktree_path || "Isolated git worktree"}
                        >
                          worktree
                        </span>
                      )}
                    </div>

                    {worker.last_summary && (
                      <div className="swarm-worker-summary" title={worker.last_summary}>
                        {worker.last_summary}
                      </div>
                    )}

                    <div className="swarm-worker-actions" onClick={(e) => e.stopPropagation()}>
                      <button
                        type="button"
                        className="swarm-mini-btn is-ping"
                        onClick={() => insertMentionIntoComposer(worker.roster_name)}
                      >
                        Ping @{worker.roster_name}
                      </button>
                      <button
                        type="button"
                        className="swarm-mini-btn"
                        onClick={() => onOpenThread(worker.thread_id)}
                      >
                        Thread
                      </button>
                      {wStatus === "working" && (
                        <button
                          type="button"
                          className="swarm-mini-btn is-stop"
                          disabled={stoppingWorkerId === worker.id}
                          onClick={() => void handleStopWorker(worker)}
                        >
                          {stoppingWorkerId === worker.id ? "Stopping…" : "Stop"}
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}

              {activeSwarm.workers.length === 0 && (
                <div className="empty-hint" style={{ padding: "8px 4px" }}>
                  No specialist workers recruited yet. Coordinator can spawn them automatically, or
                  add one below.
                </div>
              )}
            </div>

            {/* Bottom "+ Add Worker" inline recruitment form */}
            <div className="swarm-roster-footer">
              {!addWorkerOpen ? (
                <button
                  type="button"
                  className="swarm-add-worker-trigger"
                  onClick={() => setAddWorkerOpen(true)}
                >
                  + Add Worker
                </button>
              ) : (
                <form className="swarm-inline-form" onSubmit={(e) => void handleAddWorkerSubmit(e)}>
                  <div className="swarm-inline-form-head">
                    <span>Recruit Worker</span>
                    <button
                      type="button"
                      className="btn-ghost btn-xs"
                      onClick={() => setAddWorkerOpen(false)}
                    >
                      ✕
                    </button>
                  </div>

                  <div className="swarm-field-grid-2">
                    <input
                      type="text"
                      className="swarm-input"
                      value={newWorkerName}
                      onChange={(e) => setNewWorkerName(e.target.value)}
                      placeholder="roster name (e.g. verifier)"
                      required
                    />
                    <select
                      className="swarm-select-input"
                      value={newWorkerAgentId}
                      onChange={(e) => setNewWorkerAgentId(e.target.value)}
                      aria-label="Worker agent"
                    >
                      {agentOptions.map((opt) => (
                        <option key={opt.id} value={opt.id}>
                          {opt.label}
                        </option>
                      ))}
                    </select>
                  </div>

                  <div className="swarm-field-grid-2">
                    <input
                      type="text"
                      className="swarm-input"
                      value={newWorkerRole}
                      onChange={(e) => setNewWorkerRole(e.target.value)}
                      placeholder="Role (e.g. Security Triage)"
                    />
                    <select
                      className="swarm-select-input"
                      value={newWorkerWorkspaceMode}
                      onChange={(e) =>
                        setNewWorkerWorkspaceMode(e.target.value as SwarmWorkspaceMode)
                      }
                      aria-label="Workspace mode"
                    >
                      <option value="inherit">Shared workspace</option>
                      <option value="worktree">Isolated worktree</option>
                    </select>
                  </div>

                  {availableModels.length > 0 && (
                    <select
                      className="swarm-select-input"
                      value={newWorkerModel}
                      onChange={(e) => setNewWorkerModel(e.target.value)}
                      aria-label="Worker model"
                    >
                      <option value="">Default model</option>
                      {availableModels.map((m) => (
                        <option key={m} value={m}>
                          {m}
                        </option>
                      ))}
                    </select>
                  )}

                  <textarea
                    className="swarm-textarea"
                    value={newWorkerBrief}
                    onChange={(e) => setNewWorkerBrief(e.target.value)}
                    placeholder="Initial brief (optional — wakes worker immediately)"
                    rows={2}
                  />

                  <div className="swarm-inline-form-actions">
                    <button
                      type="button"
                      className="btn-ghost btn-xs"
                      onClick={() => setAddWorkerOpen(false)}
                    >
                      Cancel
                    </button>
                    <button
                      type="submit"
                      className="btn-primary btn-xs"
                      disabled={addingWorker || !sanitizeRosterName(newWorkerName)}
                    >
                      {addingWorker ? "Recruiting…" : "Add Worker"}
                    </button>
                  </div>
                </form>
              )}
            </div>
          </section>

          {/* CENTER PANE: Shared Message Board */}
          <section className="swarm-pane swarm-board-pane" aria-label="Shared Message Board">
            <div className="swarm-goal-banner">
              <div className="swarm-goal-head">
                <span className="swarm-goal-label">Swarm Goal</span>
                <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                  {activeSwarm.working_directory && (
                    <span
                      className="swarm-goal-cwd"
                      title={activeSwarm.working_directory}
                    >
                      {activeSwarm.working_directory}
                    </span>
                  )}
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    disabled={loadingDetail}
                    onClick={() => void refreshActiveSwarm(activeSwarm.id, false)}
                    title="Refresh swarm state"
                  >
                    {loadingDetail ? "Syncing…" : "Refresh"}
                  </button>
                </div>
              </div>
              <p className="swarm-goal-text">{activeSwarm.goal}</p>
            </div>

            <div className="swarm-feed-wrap">
              <div
                ref={feedRef}
                className="swarm-feed"
                onScroll={() => {
                  const el = feedRef.current;
                  if (!el) return;
                  const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
                  setShowJumpLatest(dist > 140);
                }}
              >
                {messages.map((msg) => {
                  const senderLower = msg.sender.toLowerCase();
                  const isCoord = senderLower === "coordinator";
                  const isUser = senderLower === "user";
                  const kindNorm = msg.kind.toLowerCase();
                  const mentions = extractMentions(msg);

                  return (
                    <article
                      key={msg.id}
                      className={`swarm-msg-card sender-${
                        isUser ? "user" : isCoord ? "coordinator" : "worker"
                      } kind-${kindNorm}`}
                    >
                      <div className="swarm-msg-header">
                        <div className="swarm-msg-meta-left">
                          <span className="swarm-seq-pill">#{msg.seq}</span>
                          <span
                            className={`swarm-sender-pill ${
                              isCoord ? "is-coordinator" : isUser ? "is-user" : ""
                            }`}
                          >
                            {isUser ? "user" : `@${msg.sender.replace(/^@/, "")}`}
                          </span>
                          <span className={`swarm-kind-pill kind-${kindNorm}`}>
                            {formatKindLabel(msg.kind)}
                          </span>
                        </div>
                        <span className="swarm-msg-time" title={msg.created_at}>
                          {formatClockTime(msg.created_at)}
                        </span>
                      </div>

                      {mentions.length > 0 && (
                        <div className="swarm-mentions-row">
                          {mentions.map((m) => (
                            <button
                              key={m}
                              type="button"
                              className="swarm-mention-pill"
                              onClick={() => handleMentionClick(m)}
                              title={`Inspect or ping @${m}`}
                            >
                              @{m}
                            </button>
                          ))}
                        </div>
                      )}

                      <div className="swarm-msg-body">
                        <MarkdownBody content={msg.content} />
                      </div>
                    </article>
                  );
                })}

                {messages.length === 0 && (
                  <div className="empty-hint" style={{ padding: "24px 8px", textAlign: "center" }}>
                    The shared board is ready. Post a message below with{" "}
                    <code>@all</code> or <code>@worker</code> to wake agents and steer execution.
                  </div>
                )}
              </div>

              {showJumpLatest && (
                <button
                  type="button"
                  className="swarm-jump-latest"
                  onClick={() => {
                    const el = feedRef.current;
                    if (el) {
                      el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
                    }
                    setShowJumpLatest(false);
                  }}
                >
                  ↓ Jump to latest
                </button>
              )}
            </div>

            {/* Bottom Direct-Steer Composer */}
            <form
              className="swarm-composer"
              onSubmit={(e) => void handlePostSteerMessage(e)}
            >
              <div className="swarm-quick-mentions">
                <span className="swarm-quick-mention-label">Wake:</span>
                <button
                  type="button"
                  className="swarm-mention-chip"
                  onClick={() => insertMentionIntoComposer("all")}
                >
                  @all
                </button>
                <button
                  type="button"
                  className="swarm-mention-chip"
                  onClick={() => insertMentionIntoComposer("coordinator")}
                >
                  @coordinator
                </button>
                {activeSwarm.workers.map((w) => (
                  <button
                    key={w.id}
                    type="button"
                    className="swarm-mention-chip"
                    onClick={() => insertMentionIntoComposer(w.roster_name)}
                  >
                    @{w.roster_name}
                  </button>
                ))}
              </div>

              <div className="swarm-composer-row">
                <textarea
                  ref={composerRef}
                  className="swarm-composer-input"
                  value={composerText}
                  onChange={(e) => setComposerText(e.target.value)}
                  onKeyDown={handleComposerKeyDown}
                  placeholder="Steer the swarm… e.g. @verifier also run integration tests"
                  rows={2}
                />
                <button
                  type="submit"
                  className="swarm-send-btn"
                  disabled={sendingMsg || !composerText.trim()}
                >
                  {sendingMsg ? "Sending…" : "Steer"}
                </button>
              </div>
            </form>
          </section>

          {/* RIGHT PANE: Collapsible Worker Inspector */}
          {selectedWorker && (
            <aside className="swarm-pane swarm-inspector-pane" aria-label="Worker Inspector">
              <div className="swarm-pane-head">
                <span className="swarm-pane-title">Worker Inspector</span>
                <div className="swarm-inspector-head-actions">
                  <button
                    type="button"
                    className="swarm-mini-btn"
                    disabled={inspectorLoading}
                    onClick={() => void refreshInspector(selectedWorker.thread_id, false)}
                    title="Refresh worker thread"
                  >
                    {inspectorLoading ? "Syncing…" : "Refresh"}
                  </button>
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => setSelectedWorkerId(null)}
                    title="Close inspector"
                  >
                    ✕
                  </button>
                </div>
              </div>

              <div className="swarm-inspector-meta">
                <div className="swarm-inspector-title-row">
                  <div className="swarm-worker-name-row">
                    <span
                      className={`swarm-dot status-${normalizeWorkerStatus(selectedWorker.status)}`}
                    />
                    <span className="swarm-roster-badge">@{selectedWorker.roster_name}</span>
                  </div>
                  <div style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
                    <span
                      className={`swarm-status-pill status-${normalizeWorkerStatus(
                        selectedWorker.status
                      )}`}
                    >
                      {normalizeWorkerStatus(selectedWorker.status)}
                    </span>
                    {normalizeWorkerStatus(selectedWorker.status) === "working" && (
                      <button
                        type="button"
                        className="swarm-mini-btn is-stop"
                        disabled={stoppingWorkerId === selectedWorker.id}
                        onClick={() => void handleStopWorker(selectedWorker)}
                      >
                        {stoppingWorkerId === selectedWorker.id ? "…" : "Stop"}
                      </button>
                    )}
                  </div>
                </div>

                {selectedWorker.role && (
                  <div className="swarm-worker-role">{selectedWorker.role}</div>
                )}

                <div className="swarm-worker-chips">
                  <span className="swarm-chip chip-agent">{selectedWorker.agent_id}</span>
                  {selectedWorker.model && (
                    <span className="swarm-chip chip-model">{selectedWorker.model}</span>
                  )}
                  <span className="swarm-chip">seen #{selectedWorker.last_seen_seq}</span>
                </div>

                {selectedWorker.worktree_path && (
                  <div
                    className="swarm-inspector-worktree"
                    title={selectedWorker.worktree_path}
                  >
                    worktree: {selectedWorker.worktree_path}
                  </div>
                )}
              </div>

              <div ref={inspectorFeedRef} className="swarm-inspector-messages">
                {inspectorLoading && inspectorMessages.length === 0 ? (
                  <div className="empty-hint">Loading worker thread…</div>
                ) : inspectorSegments.length === 0 ? (
                  <div className="empty-hint">
                    No messages in this worker&apos;s thread yet. Send a quick steer message below
                    to wake <code>@{selectedWorker.roster_name}</code> immediately.
                  </div>
                ) : (
                  <div className="unified-thread-stream is-narrow">
                    {inspectorSegments.map((seg) => {
                      if (seg.kind === "tool-group") {
                        return <WorkerToolBatch key={seg.id} tools={seg.tools} />;
                      }

                      const m = seg.message;
                      if (m.role === "tool") {
                        return <ToolStepCard key={m.id} message={m} />;
                      }

                      if (m.role === "user") {
                        return (
                          <CollapsiblePromptBubble
                            key={m.id}
                            content={m.content || "(empty)"}
                            timestamp={m.created_at}
                            collapseThreshold={320}
                          />
                        );
                      }

                      const timeLabel = formatClockTime(m.created_at);
                      return (
                        <article key={m.id} className="mc-assistant-turn">
                          <div className="mc-assistant-head">
                            <AssistantHexBadge />
                            <span className="thread-speaker-pill">
                              @{selectedWorker.roster_name}
                            </span>
                            {selectedWorker.model && (
                              <span className="thread-model-pill" title={selectedWorker.model}>
                                {selectedWorker.model}
                              </span>
                            )}
                            {timeLabel && <span className="mc-turn-time">{timeLabel}</span>}
                            {m.content && (
                              <button
                                type="button"
                                className="mc-copy-btn"
                                title="Copy response markdown"
                                onClick={() => void handleCopyInspectorMsg(m.id, m.content)}
                              >
                                {copiedInspectorMsgId === m.id ? "Copied" : "Copy"}
                              </button>
                            )}
                          </div>

                          {m.reasoning_text && m.reasoning_text.trim().length > 0 && (
                            <div className="mc-assistant-indent">
                              <ThreadThinkingBlock content={m.reasoning_text} />
                            </div>
                          )}

                          <div className="mc-assistant-body">
                            <MarkdownBody content={m.content || "(empty)"} />
                          </div>
                        </article>
                      );
                    })}

                    {normalizeWorkerStatus(selectedWorker.status) === "working" && (
                      <article className="mc-assistant-turn msg-streaming" aria-live="polite">
                        <div className="mc-assistant-head">
                          <AssistantHexBadge streaming />
                          <span className="thread-speaker-pill">
                            @{selectedWorker.roster_name}
                          </span>
                          <span className="streaming-label">Working</span>
                        </div>
                        <div className="mc-assistant-body">
                          <div className="thread-working-row">
                            <span className="mc-thinking-dot" aria-hidden="true" />
                            <span>Executing task on thread…</span>
                          </div>
                        </div>
                      </article>
                    )}
                  </div>
                )}
              </div>

              {/* Compact Quick Steer Worker + Open Full Thread Footer */}
              <form
                className="swarm-inspector-steer"
                onSubmit={(e) => void handleQuickSteerWorker(e)}
              >
                <div className="swarm-inspector-steer-top">
                  <span className="swarm-inspector-steer-label truncate">
                    Quick Steer <code>@{selectedWorker.roster_name}</code>
                  </span>
                  <button
                    type="button"
                    className="swarm-mini-btn is-ping"
                    onClick={() => onOpenThread(selectedWorker.thread_id)}
                    title="Open this worker's full Jarvis Thread"
                  >
                    Open Full Thread ↗
                  </button>
                </div>
                <div className="swarm-inspector-steer-row">
                  <textarea
                    className="swarm-inspector-steer-input"
                    value={workerSteerText}
                    onChange={(e) => setWorkerSteerText(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !e.shiftKey) {
                        e.preventDefault();
                        void handleQuickSteerWorker();
                      }
                    }}
                    placeholder={`Message @${selectedWorker.roster_name}…`}
                    rows={1}
                    aria-label={`Message @${selectedWorker.roster_name}`}
                  />
                  <button
                    type="submit"
                    className="swarm-inspector-steer-send"
                    disabled={sendingWorkerSteer || !workerSteerText.trim()}
                  >
                    {sendingWorkerSteer ? "…" : "Send"}
                  </button>
                </div>
              </form>
            </aside>
          )}
        </div>
      )}

      {/* Launch New Swarm Modal */}
      {launchOpen && (
        <div
          className="swarm-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="Launch New Swarm"
          onClick={(e) => {
            if (e.target === e.currentTarget && !launching) setLaunchOpen(false);
          }}
        >
          <form className="swarm-modal" onSubmit={(e) => void handleLaunchSwarm(e)}>
            <div className="swarm-modal-head">
              <div>
                <h3 className="swarm-modal-title">Launch New Swarm</h3>
                <p className="swarm-modal-sub">
                  Define a shared goal and let the coordinator auto-plan or pre-configure specialist
                  workers.
                </p>
              </div>
              <button
                type="button"
                className="btn-ghost btn-xs"
                disabled={launching}
                onClick={() => setLaunchOpen(false)}
              >
                ✕
              </button>
            </div>

            <div className="swarm-modal-body">
              <div className="swarm-form-field">
                <label className="swarm-form-label" htmlFor="swarm-goal-input">
                  <span>Goal *</span>
                </label>
                <textarea
                  id="swarm-goal-input"
                  className="swarm-textarea"
                  value={launchGoal}
                  onChange={(e) => setLaunchGoal(e.target.value)}
                  placeholder="Audit authentication module, write unit tests, and update docs"
                  rows={3}
                  required
                  autoFocus
                />
              </div>

              <div className="swarm-field-grid-2">
                <div className="swarm-form-field">
                  <label className="swarm-form-label" htmlFor="swarm-title-input">
                    <span>Title (optional)</span>
                  </label>
                  <input
                    id="swarm-title-input"
                    type="text"
                    className="swarm-input"
                    value={launchTitle}
                    onChange={(e) => setLaunchTitle(e.target.value)}
                    placeholder="Auto-derived from goal if blank"
                  />
                </div>

                <div className="swarm-form-field">
                  <label className="swarm-form-label" htmlFor="swarm-workdir-input">
                    <span>Working Directory</span>
                  </label>
                  <div className="swarm-dir-row">
                    <input
                      id="swarm-workdir-input"
                      type="text"
                      className="swarm-input"
                      value={launchWorkDir}
                      onChange={(e) => setLaunchWorkDir(e.target.value)}
                      placeholder="Workspace path"
                    />
                    <button
                      type="button"
                      className="btn-secondary-sm"
                      disabled={pickingDir}
                      onClick={() => void handlePickLaunchDir()}
                    >
                      {pickingDir ? "…" : "Browse"}
                    </button>
                  </div>
                </div>
              </div>

              {/* Execution Mode */}
              <div className="swarm-mode-box">
                <label className="swarm-toggle-row">
                  <input
                    type="checkbox"
                    checked={launchAutoPlan}
                    onChange={(e) => setLaunchAutoPlan(e.target.checked)}
                  />
                  <div>
                    <div className="swarm-toggle-title">Auto-plan with Coordinator</div>
                    <div className="swarm-toggle-desc">
                      Coordinator immediately analyzes the goal, recruits needed workers, and posts
                      scoped briefs to the board.
                    </div>
                  </div>
                </label>

                <div className="swarm-worker-drafts-head">
                  <span className="swarm-form-label" style={{ margin: 0 }}>
                    Pre-configured Workers ({launchWorkers.length})
                  </span>
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    onClick={handleAddDraftWorker}
                  >
                    + Add Worker
                  </button>
                </div>

                {launchWorkers.map((draft, idx) => (
                  <div key={draft.key} className="swarm-worker-draft-row">
                    <div className="swarm-worker-draft-top">
                      <span className="swarm-form-label">Worker #{idx + 1}</span>
                      <button
                        type="button"
                        className="btn-ghost btn-xs"
                        onClick={() => handleRemoveDraftWorker(draft.key)}
                      >
                        Remove
                      </button>
                    </div>

                    <div className="swarm-worker-draft-grid">
                      <input
                        type="text"
                        className="swarm-input"
                        value={draft.roster_name}
                        onChange={(e) =>
                          handleUpdateDraftWorker(draft.key, { roster_name: e.target.value })
                        }
                        placeholder="roster_name (e.g. backend)"
                        required
                      />
                      <select
                        className="swarm-select-input"
                        value={draft.agent_id}
                        onChange={(e) =>
                          handleUpdateDraftWorker(draft.key, { agent_id: e.target.value })
                        }
                        aria-label="Agent"
                      >
                        {agentOptions.map((opt) => (
                          <option key={opt.id} value={opt.id}>
                            {opt.label}
                          </option>
                        ))}
                      </select>
                      <input
                        type="text"
                        className="swarm-input"
                        value={draft.role}
                        onChange={(e) =>
                          handleUpdateDraftWorker(draft.key, { role: e.target.value })
                        }
                        placeholder="Role (e.g. Backend Engineer)"
                      />
                      <select
                        className="swarm-select-input"
                        value={draft.workspace_mode}
                        onChange={(e) =>
                          handleUpdateDraftWorker(draft.key, {
                            workspace_mode: e.target.value as SwarmWorkspaceMode,
                          })
                        }
                        aria-label="Workspace mode"
                      >
                        <option value="inherit">Shared workspace</option>
                        <option value="worktree">Isolated git worktree</option>
                      </select>
                    </div>

                    {availableModels.length > 0 && (
                      <select
                        className="swarm-select-input"
                        value={draft.model}
                        onChange={(e) =>
                          handleUpdateDraftWorker(draft.key, { model: e.target.value })
                        }
                        aria-label="Model override"
                      >
                        <option value="">Default model</option>
                        {availableModels.map((m) => (
                          <option key={m} value={m}>
                            {m}
                          </option>
                        ))}
                      </select>
                    )}

                    <input
                      type="text"
                      className="swarm-input"
                      value={draft.brief}
                      onChange={(e) =>
                        handleUpdateDraftWorker(draft.key, { brief: e.target.value })
                      }
                      placeholder="Optional initial brief for this worker…"
                    />
                  </div>
                ))}
              </div>
            </div>

            <div className="swarm-modal-foot">
              <button
                type="button"
                className="btn-ghost"
                disabled={launching}
                onClick={() => setLaunchOpen(false)}
              >
                Cancel
              </button>
              <button
                type="submit"
                className="btn-primary"
                disabled={launching || !launchGoal.trim()}
              >
                {launching ? "Launching Swarm…" : "Launch Swarm"}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
};
