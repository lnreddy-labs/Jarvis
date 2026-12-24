import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient, type ApprovalDecisionPayload } from "../lib/client";
import { emitToast } from "../lib/toast";
import { cleanReasoningForDisplay } from "../lib/reasoning";
import type {
  AddSwarmWorkerRequest,
  AgentSummary,
  ApprovalRecord,
  CreateSwarmRequest,
  MergeSwarmWorktreeResponse,
  MessageRecord,
  SwarmDetailResponse,
  SwarmMessageRecord,
  SwarmRecord,
  SwarmWorkerRecord,
  SwarmWorkspaceMode,
  SwarmWorktreeDiffResponse,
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

  const trimmed = useMemo(() => cleanReasoningForDisplay(content), [content]);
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

const RefreshIcon: React.FC<{ spinning?: boolean }> = ({ spinning = false }) => (
  <svg
    width="13"
    height="13"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="2"
    strokeLinecap="round"
    strokeLinejoin="round"
    className={spinning ? "swarm-spin" : undefined}
    aria-hidden="true"
  >
    <path d="M21 12a9 9 0 1 1-2.64-6.36L21 8" />
    <path d="M21 3v5h-5" />
  </svg>
);

const TrashIcon: React.FC = () => (
  <svg
    width="13"
    height="13"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.9"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <path d="M3 6h18" />
    <path d="M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2" />
    <path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6" />
  </svg>
);

const FolderIcon: React.FC = () => (
  <svg
    width="11"
    height="11"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="2"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
  </svg>
);

const GitDiffIcon: React.FC = () => (
  <svg
    width="12"
    height="12"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="2"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <circle cx="18" cy="18" r="3" />
    <circle cx="6" cy="6" r="3" />
    <path d="M13 6h3a2 2 0 0 1 2 2v7" />
    <path d="M6 9v12" />
  </svg>
);

export interface SwarmBoardProps {
  agents: AgentSummary[];
  availableModels?: string[];
  defaultWorkingDirectory?: string;
  swarmRevision?: number;
  initialSwarmId?: string | null;
  selectionNonce?: number;
  /** When rendered inside a Mission detail pane, collapses to a 1-pane stage with horizontal roster strip */
  embedded?: boolean;
  /** Locks the board to a single Mission-owned swarm ID and hides the swarm switcher / + New controls */
  lockedSwarmId?: string | null;
  onOpenThread: (threadId: string) => void;
  onSwarmsLoaded?: (swarms: SwarmRecord[]) => void;
  approvals?: ApprovalRecord[];
  onDecideApproval?: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onOpenApprovals?: () => void;
}

type StageView =
  | { kind: "board" }
  | { kind: "coordinator" }
  | { kind: "worker"; workerId: string };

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

function getPathBasename(rawPath: string): string {
  const cleaned = rawPath.trim().replace(/[\\/]+$/, "");
  if (!cleaned) return "";
  const parts = cleaned.split(/[\\/]/);
  return parts[parts.length - 1] || cleaned;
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
): "working" | "blocked" | "waiting" | "done" | "error" | "stopped" {
  const s = status.toLowerCase();
  if (s === "working") return "working";
  if (s === "blocked") return "blocked";
  if (s === "done") return "done";
  if (s === "error") return "error";
  if (s === "stopped") return "stopped";
  return "waiting";
}

function formatWorkerCompactStatus(
  status: "working" | "blocked" | "waiting" | "done" | "error" | "stopped"
): string {
  switch (status) {
    case "working":
      return "Working";
    case "blocked":
      return "Approval";
    case "done":
      return "Done";
    case "error":
      return "Err";
    case "stopped":
      return "Stop";
    default:
      return "Wait";
  }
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

function getBoardEventTag(
  content: string
): "watchdog" | "merge" | "recovery" | "stopped" | "approval" | null {
  const trimmed = content.trimStart();
  if (/^\[watchdog\]/i.test(trimmed)) return "watchdog";
  if (/^\[merge\]/i.test(trimmed)) return "merge";
  if (/^\[recovery\]/i.test(trimmed)) return "recovery";
  if (/^\[stopped\]/i.test(trimmed)) return "stopped";
  if (/^\[approval\]/i.test(trimmed)) return "approval";
  return null;
}

function summarizeApprovalDetail(approval: ApprovalRecord): string {
  const reason = approval.reason?.trim();
  if (reason) {
    const cleaned = reason.replace(/\s+/g, " ");
    return cleaned.length > 110 ? `${cleaned.slice(0, 110)}…` : cleaned;
  }
  if (approval.tool_args && typeof approval.tool_args === "object") {
    const rec = approval.tool_args as Record<string, unknown>;
    const candidates = [
      rec.command,
      rec.path,
      rec.file_path,
      rec.url,
      rec.query,
      rec.description,
      rec.prompt,
    ];
    for (const val of candidates) {
      if (typeof val === "string" && val.trim()) {
        const cleaned = val.trim().replace(/\s+/g, " ");
        return cleaned.length > 110 ? `${cleaned.slice(0, 110)}…` : cleaned;
      }
    }
  }
  return "Action requires your approval before the worker can continue.";
}

function classifyDiffLine(line: string): "file" | "meta" | "hunk" | "add" | "del" | "ctx" {
  if (line.startsWith("diff --git ")) return "file";
  if (
    line.startsWith("+++") ||
    line.startsWith("---") ||
    line.startsWith("index ") ||
    line.startsWith("new file mode") ||
    line.startsWith("deleted file mode")
  ) {
    return "meta";
  }
  if (line.startsWith("@@")) return "hunk";
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "del";
  return "ctx";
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
  embedded = false,
  lockedSwarmId = null,
  onOpenThread,
  onSwarmsLoaded,
  approvals = [],
  onDecideApproval,
  onOpenApprovals,
}) => {
  const isEmbedded = Boolean(embedded || lockedSwarmId);
  const resolvedInitialId = lockedSwarmId ?? initialSwarmId ?? null;

  const [swarms, setSwarms] = useState<SwarmRecord[]>([]);
  const swarmsRef = useRef<SwarmRecord[]>([]);
  const [selectedSwarmId, setSelectedSwarmId] = useState<string | null>(resolvedInitialId);
  const initialSwarmIdRef = useRef<string | null>(resolvedInitialId);
  initialSwarmIdRef.current = resolvedInitialId;
  const onSwarmsLoadedRef = useRef(onSwarmsLoaded);
  onSwarmsLoadedRef.current = onSwarmsLoaded;

  const [detail, setDetail] = useState<SwarmDetailResponse | null>(null);
  const detailSwarmIdRef = useRef<string | null>(null);
  detailSwarmIdRef.current = detail?.swarm.id ?? null;

  const [loadingList, setLoadingList] = useState(!isEmbedded);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 2-pane Main Stage view state
  const [stageView, setStageView] = useState<StageView>({ kind: "board" });
  const [goalExpanded, setGoalExpanded] = useState(false);

  // Active thread view state (shared by Coordinator & Worker stage views)
  const [threadMessages, setThreadMessages] = useState<MessageRecord[]>([]);
  const [threadLoading, setThreadLoading] = useState(false);
  const [threadSteerText, setThreadSteerText] = useState("");
  const [sendingThreadSteer, setSendingThreadSteer] = useState(false);
  const [copiedThreadMsgId, setCopiedThreadMsgId] = useState<string | null>(null);
  const threadFeedRef = useRef<HTMLDivElement | null>(null);
  const prevThreadCountRef = useRef(0);

  // Topbar actions
  const [updatingStatus, setUpdatingStatus] = useState(false);
  const [stoppingSwarm, setStoppingSwarm] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [stoppingWorkerId, setStoppingWorkerId] = useState<string | null>(null);
  const [retryingWorkerId, setRetryingWorkerId] = useState<string | null>(null);
  const [decidingApprovalId, setDecidingApprovalId] = useState<string | null>(null);

  // Live worker model switcher + inline toast confirmation
  const [switchingModelWorkerId, setSwitchingModelWorkerId] = useState<string | null>(null);
  const [toastMessage, setToastMessage] = useState<string | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  // Worktree Diff / Merge modal
  const [diffModalWorker, setDiffModalWorker] = useState<SwarmWorkerRecord | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [diffError, setDiffError] = useState<string | null>(null);
  const [diffData, setDiffData] = useState<SwarmWorktreeDiffResponse | null>(null);
  const [mergeCommitMessage, setMergeCommitMessage] = useState("");
  const [mergeCleanupWorktree, setMergeCleanupWorktree] = useState(false);
  const [mergingWorktree, setMergingWorktree] = useState(false);
  const [mergeResult, setMergeResult] = useState<MergeSwarmWorktreeResponse | null>(null);

  // Shared board composer + @ mention autocomplete
  const [composerText, setComposerText] = useState("");
  const [sendingMsg, setSendingMsg] = useState(false);
  const [mentionQuery, setMentionQuery] = useState<{ start: number; query: string } | null>(null);
  const [mentionIndex, setMentionIndex] = useState(0);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const feedRef = useRef<HTMLDivElement | null>(null);
  const [showJumpLatest, setShowJumpLatest] = useState(false);
  const prevMsgCountRef = useRef(0);

  // Add Worker modal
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
    if (stageView.kind !== "worker" || !activeSwarm) return null;
    return activeSwarm.workers.find((w) => w.id === stageView.workerId) ?? null;
  }, [stageView, activeSwarm]);

  // Active thread metadata when Main Stage is in Coordinator or Worker view
  const activeStageThread = useMemo(() => {
    if (!activeSwarm) return null;
    if (stageView.kind === "coordinator") {
      return {
        kind: "coordinator" as const,
        key: `coord:${activeSwarm.id}`,
        threadId: activeSwarm.coordinator_thread_id ?? null,
        rosterName: "coordinator",
        role: "Mission Coordinator",
        agentId: null as string | null,
        model: null as string | null,
        worktreePath: null as string | null,
        isWorktree: false,
        status: normalizeSwarmStatus(activeSwarm.status),
        isWorking: false,
        worker: null as SwarmWorkerRecord | null,
      };
    }
    if (stageView.kind === "worker" && selectedWorker) {
      const wStatus = normalizeWorkerStatus(selectedWorker.status);
      return {
        kind: "worker" as const,
        key: `worker:${selectedWorker.id}`,
        threadId: selectedWorker.thread_id,
        rosterName: selectedWorker.roster_name,
        role: selectedWorker.role,
        agentId: selectedWorker.agent_id,
        model: selectedWorker.model ?? null,
        worktreePath: selectedWorker.worktree_path ?? null,
        isWorktree: selectedWorker.workspace_mode === "worktree" || Boolean(selectedWorker.worktree_path),
        status: wStatus,
        isWorking: wStatus === "working",
        worker: selectedWorker,
      };
    }
    return null;
  }, [activeSwarm, stageView, selectedWorker]);

  // Fall back to board if selected worker no longer exists in the active swarm
  useEffect(() => {
    if (
      stageView.kind === "worker" &&
      activeSwarm &&
      !activeSwarm.workers.some((w) => w.id === stageView.workerId)
    ) {
      setStageView({ kind: "board" });
      setThreadMessages([]);
    }
  }, [stageView, activeSwarm]);

  const commitSwarms = useCallback(
    (updater: (prev: SwarmRecord[]) => SwarmRecord[], notifyParent = true) => {
      const next = updater(swarmsRef.current);
      swarmsRef.current = next;
      setSwarms(next);
      if (notifyParent) {
        onSwarmsLoadedRef.current?.(next);
      }
      return next;
    },
    []
  );

  const refreshSwarmsList = useCallback(
    async (silent = false) => {
      if (isEmbedded && initialSwarmIdRef.current) {
        setLoadingList(false);
        return;
      }
      if (!silent) setLoadingList(true);
      try {
        const list = await jarvisClient.listSwarms();
        commitSwarms(() => list, true);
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
    [commitSwarms, isEmbedded]
  );

  const refreshActiveSwarm = useCallback(
    async (swarmId: string, silent = false) => {
      if (!silent) setLoadingDetail(true);
      try {
        const resp = await jarvisClient.getSwarm(swarmId);
        setDetail(resp);
        // Never invoke parent store updates inside a React setState updater, and
        // avoid clobbering the full swarms list when embedded with a single locked swarm.
        commitSwarms(
          (prev) => {
            const exists = prev.some((s) => s.id === resp.swarm.id);
            return exists
              ? prev.map((s) => (s.id === resp.swarm.id ? resp.swarm : s))
              : [resp.swarm, ...prev];
          },
          !isEmbedded
        );
        setError(null);
      } catch (err) {
        if (!silent) {
          setError(err instanceof Error ? err.message : "Failed to load swarm details");
        }
      } finally {
        if (!silent) setLoadingDetail(false);
      }
    },
    [commitSwarms, isEmbedded]
  );

  const refreshThreadMessages = useCallback(async (threadId: string, silent = false) => {
    if (!silent) setThreadLoading(true);
    try {
      const msgs = await jarvisClient.listMessages(threadId);
      setThreadMessages(msgs);
    } catch {
      // Keep previous messages on transient error
    } finally {
      if (!silent) setThreadLoading(false);
    }
  }, []);

  // Sync selection whenever caller requests a specific swarm ID (or lockedSwarmId changes)
  useEffect(() => {
    const targetId = lockedSwarmId ?? initialSwarmId;
    if (!targetId) return;
    setSelectedSwarmId(targetId);
    setStageView({ kind: "board" });
    setGoalExpanded(false);
    setConfirmDelete(false);
  }, [lockedSwarmId, initialSwarmId, selectionNonce]);

  // Initial load + refresh on WebSocket swarmRevision changes
  useEffect(() => {
    void refreshSwarmsList(swarmRevision > 0);
  }, [refreshSwarmsList, swarmRevision]);

  const effectiveSwarmId = lockedSwarmId ?? selectedSwarmId;

  // Load detail when effectiveSwarmId, selectionNonce, or swarmRevision changes
  useEffect(() => {
    if (!effectiveSwarmId) {
      setDetail(null);
      setStageView({ kind: "board" });
      setThreadMessages([]);
      return;
    }
    setConfirmDelete(false);
    void refreshActiveSwarm(effectiveSwarmId, detailSwarmIdRef.current === effectiveSwarmId);
  }, [effectiveSwarmId, selectionNonce, swarmRevision, refreshActiveSwarm]);

  // Reset thread view state when switching between coordinator/workers
  const activeStageKey = activeStageThread?.key ?? null;
  const activeStageThreadId = activeStageThread?.threadId ?? null;

  useEffect(() => {
    setThreadSteerText("");
    setThreadMessages([]);
    prevThreadCountRef.current = 0;
  }, [activeStageKey]);

  // Load thread messages when viewing Coordinator or Worker thread, or when swarmRevision ticks
  useEffect(() => {
    if (!activeStageThreadId) {
      setThreadMessages([]);
      return;
    }
    void refreshThreadMessages(activeStageThreadId, threadMessages.length > 0);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeStageThreadId, swarmRevision, refreshThreadMessages]);

  // Auto-scroll thread stream when new messages arrive
  useEffect(() => {
    const el = threadFeedRef.current;
    if (!el) return;
    const prevCount = prevThreadCountRef.current;
    prevThreadCountRef.current = threadMessages.length;
    if (threadMessages.length > prevCount) {
      const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
      if (prevCount === 0 || dist < 140) {
        el.scrollTo({ top: el.scrollHeight, behavior: prevCount === 0 ? "auto" : "smooth" });
      }
    }
  }, [threadMessages.length, activeStageKey]);

  const threadSegments = useMemo(
    () => groupWorkerMessages(threadMessages.slice(-80)),
    [threadMessages]
  );

  // Gentle 2.5s polling while active swarm has a working/blocked worker or coordinator auto-planning
  const hasWorkingWorker = useMemo(
    () => Boolean(activeSwarm?.workers.some((w) => normalizeWorkerStatus(w.status) === "working")),
    [activeSwarm]
  );
  const hasBlockedWorker = useMemo(
    () => Boolean(activeSwarm?.workers.some((w) => normalizeWorkerStatus(w.status) === "blocked")),
    [activeSwarm]
  );
  const hasActiveOrBlockedWorker = hasWorkingWorker || hasBlockedWorker;

  const { swarmPendingApprovals, rosterNameByThreadId, pendingApprovalThreadIds } = useMemo(() => {
    const nameMap = new Map<string, string>();
    const threadIds = new Set<string>();
    if (activeSwarm) {
      if (activeSwarm.coordinator_thread_id) {
        nameMap.set(activeSwarm.coordinator_thread_id, "coordinator");
        threadIds.add(activeSwarm.coordinator_thread_id);
      }
      for (const w of activeSwarm.workers) {
        nameMap.set(w.thread_id, w.roster_name);
        threadIds.add(w.thread_id);
      }
    }
    const pending = approvals.filter(
      (a) => a.status === "pending" && threadIds.has(a.thread_id)
    );
    const pendingThreads = new Set(pending.map((a) => a.thread_id));
    return {
      swarmPendingApprovals: pending,
      rosterNameByThreadId: nameMap,
      pendingApprovalThreadIds: pendingThreads,
    };
  }, [activeSwarm, approvals]);

  const activeSwarmNormStatus = activeSwarm ? normalizeSwarmStatus(activeSwarm.status) : "active";
  const shouldPoll =
    Boolean(effectiveSwarmId) &&
    (hasActiveOrBlockedWorker ||
      swarmPendingApprovals.length > 0 ||
      (stageView.kind === "coordinator" && activeSwarmNormStatus === "active"));

  useEffect(() => {
    if (!effectiveSwarmId || !shouldPoll) return;
    const id = window.setInterval(() => {
      void refreshActiveSwarm(effectiveSwarmId, true);
      if (activeStageThreadId) {
        void refreshThreadMessages(activeStageThreadId, true);
      }
    }, 2500);
    return () => window.clearInterval(id);
  }, [effectiveSwarmId, shouldPoll, activeStageThreadId, refreshActiveSwarm, refreshThreadMessages]);

  // Auto-scroll shared board feed when new messages arrive if near bottom
  useEffect(() => {
    if (stageView.kind !== "board") return;
    const el = feedRef.current;
    if (!el) return;
    const prevCount = prevMsgCountRef.current;
    prevMsgCountRef.current = messages.length;
    if (messages.length > prevCount) {
      const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
      if (prevCount === 0 || distanceFromBottom < 140) {
        el.scrollTo({ top: el.scrollHeight, behavior: prevCount === 0 ? "auto" : "smooth" });
        setShowJumpLatest(false);
      } else {
        setShowJumpLatest(true);
      }
    }
  }, [messages.length, effectiveSwarmId, stageView.kind]);

  // Reset board scroll tracking when switching swarms or returning to board
  useEffect(() => {
    prevMsgCountRef.current = 0;
    setShowJumpLatest(false);
  }, [effectiveSwarmId, stageView.kind]);

  const showToast = useCallback((message: string) => {
    setToastMessage(message);
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToastMessage(null);
      toastTimerRef.current = null;
    }, 3400);
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  // Close Launch, Add Worker, or Diff/Merge modal on Escape
  useEffect(() => {
    if (!launchOpen && !addWorkerOpen && !diffModalWorker) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (diffModalWorker && !mergingWorktree) {
        setDiffModalWorker(null);
        return;
      }
      if (launchOpen && !launching) setLaunchOpen(false);
      if (addWorkerOpen && !addingWorker) setAddWorkerOpen(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [launchOpen, launching, addWorkerOpen, addingWorker, diffModalWorker, mergingWorktree]);

  // Inline mission stats
  const kpis = useMemo(() => {
    const workers = activeSwarm?.workers ?? [];
    let working = 0;
    let blocked = 0;
    let waiting = 0;
    let done = 0;
    let worktrees = 0;
    for (const w of workers) {
      const st = normalizeWorkerStatus(w.status);
      if (st === "working") working += 1;
      else if (st === "blocked") blocked += 1;
      else if (st === "waiting") waiting += 1;
      else if (st === "done") done += 1;
      if (w.workspace_mode === "worktree") worktrees += 1;
    }
    return {
      working,
      blocked,
      waiting,
      done,
      messages: Math.max(messages.length, activeSwarm?.message_count ?? 0),
      worktrees,
    };
  }, [activeSwarm, messages.length]);

  const insertMentionIntoComposer = useCallback((target: string) => {
    const tag = `@${target.replace(/^@/, "")} `;
    setStageView({ kind: "board" });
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
    const next = [...launchWorkers, createEmptyDraft(launchWorkers.length)];
    setLaunchWorkers(next);
    if (launchWorkers.length === 0) {
      setLaunchAutoPlan(false);
    }
  };

  const handleUpdateDraftWorker = (key: string, patch: Partial<WorkerDraft>) => {
    setLaunchWorkers((prev) => prev.map((w) => (w.key === key ? { ...w, ...patch } : w)));
  };

  const handleRemoveDraftWorker = (key: string) => {
    const next = launchWorkers.filter((w) => w.key !== key);
    setLaunchWorkers(next);
    if (next.length === 0) {
      setLaunchAutoPlan(true);
    }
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
      setStageView({ kind: "board" });
      setGoalExpanded(false);
      setThreadMessages([]);
      commitSwarms(
        (prev) => [created.swarm, ...prev.filter((s) => s.id !== created.swarm.id)],
        !isEmbedded
      );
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
      commitSwarms(
        (prev) => prev.map((s) => (s.id === updated.id ? updated : s)),
        !isEmbedded
      );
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
      setStageView({ kind: "board" });
      setThreadMessages([]);
      const next = commitSwarms(
        (prev) => prev.filter((s) => s.id !== removedId),
        !isEmbedded
      );
      const nextSelected = next[0]?.id ?? null;
      setSelectedSwarmId(nextSelected);
      if (!nextSelected) setDetail(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete swarm");
    } finally {
      setDeleting(false);
    }
  };

  const handleStopSwarm = async () => {
    if (!activeSwarm || stoppingSwarm) return;
    setStoppingSwarm(true);
    setError(null);
    try {
      const updated = await jarvisClient.stopSwarm(activeSwarm.id);
      setDetail((prev) => (prev ? { ...prev, swarm: updated } : prev));
      commitSwarms(
        (prev) => prev.map((s) => (s.id === updated.id ? updated : s)),
        !isEmbedded
      );
      emitToast({
        kind: "info",
        title: "Stopped swarm",
        detail: "All active workers canceled.",
      });
      await refreshActiveSwarm(activeSwarm.id, true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to stop swarm");
    } finally {
      setStoppingSwarm(false);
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

  const handleRetryWorker = async (worker: SwarmWorkerRecord) => {
    if (!activeSwarm || retryingWorkerId) return;
    setRetryingWorkerId(worker.id);
    setError(null);
    try {
      const updated = await jarvisClient.retrySwarmWorker(activeSwarm.id, worker.id);
      setDetail((prev) => {
        if (!prev || prev.swarm.id !== activeSwarm.id) return prev;
        return {
          ...prev,
          swarm: {
            ...prev.swarm,
            workers: prev.swarm.workers.map((w) => (w.id === updated.id ? updated : w)),
          },
        };
      });
      emitToast({
        kind: "ok",
        title: `Restarted @${worker.roster_name}`,
      });
      await refreshActiveSwarm(activeSwarm.id, true);
      if (worker.thread_id) {
        void refreshThreadMessages(worker.thread_id, true);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to restart @${worker.roster_name}`);
    } finally {
      setRetryingWorkerId(null);
    }
  };

  const handleSwarmApprovalDecision = async (
    approval: ApprovalRecord,
    payload: ApprovalDecisionPayload
  ) => {
    if (decidingApprovalId) return;
    const targetName = rosterNameByThreadId.get(approval.thread_id) ?? approval.agent_id;
    setDecidingApprovalId(approval.id);
    setError(null);
    try {
      if (onDecideApproval) {
        await onDecideApproval(approval.id, payload);
      } else {
        await jarvisClient.decideApproval(approval.id, payload);
      }
      if (payload.approved) {
        emitToast({
          kind: "ok",
          title:
            payload.scope === "session"
              ? `Allowed ${approval.tool_name} for session`
              : `Approved ${approval.tool_name}`,
          detail: `@${targetName} resumed.`,
        });
      } else {
        emitToast({
          kind: "info",
          title: `Denied ${approval.tool_name}`,
          detail: `@${targetName} notified.`,
        });
      }
      if (activeSwarm) {
        void refreshActiveSwarm(activeSwarm.id, true);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to submit approval decision");
      emitToast({
        kind: "err",
        title: "Approval action failed",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setDecidingApprovalId(null);
    }
  };

  const handleSwitchWorkerModel = async (worker: SwarmWorkerRecord, nextModel: string) => {
    if (!activeSwarm || switchingModelWorkerId) return;
    const trimmed = nextModel.trim();
    if (!trimmed || trimmed === (worker.model ?? "").trim()) return;
    setSwitchingModelWorkerId(worker.id);
    setError(null);
    try {
      const updated = await jarvisClient.updateSwarmWorkerModel(activeSwarm.id, worker.id, {
        model: trimmed,
      });
      setDetail((prev) => {
        if (!prev || prev.swarm.id !== activeSwarm.id) return prev;
        return {
          ...prev,
          swarm: {
            ...prev.swarm,
            workers: prev.swarm.workers.map((w) => (w.id === updated.id ? updated : w)),
          },
        };
      });
      commitSwarms(
        (prev) =>
          prev.map((sw) =>
            sw.id === activeSwarm.id
              ? { ...sw, workers: sw.workers.map((w) => (w.id === updated.id ? updated : w)) }
              : sw
          ),
        !isEmbedded
      );
      showToast(`Switched @${worker.roster_name} to ${updated.model || trimmed}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to switch @${worker.roster_name} model`);
    } finally {
      setSwitchingModelWorkerId(null);
    }
  };

  const fetchWorkerDiff = useCallback(async (swarmId: string, workerId: string) => {
    setDiffLoading(true);
    setDiffError(null);
    try {
      const resp = await jarvisClient.getSwarmWorkerDiff(swarmId, workerId);
      setDiffData(resp);
    } catch (err) {
      setDiffError(err instanceof Error ? err.message : "Failed to load worktree diff");
      setDiffData(null);
    } finally {
      setDiffLoading(false);
    }
  }, []);

  const handleOpenDiffModal = (worker: SwarmWorkerRecord) => {
    if (!activeSwarm) return;
    setDiffModalWorker(worker);
    setDiffData(null);
    setDiffError(null);
    setMergeCommitMessage("");
    setMergeCleanupWorktree(false);
    setMergeResult(null);
    void fetchWorkerDiff(activeSwarm.id, worker.id);
  };

  const handleMergeWorktree = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeSwarm || !diffModalWorker || mergingWorktree) return;
    setMergingWorktree(true);
    setDiffError(null);
    setMergeResult(null);
    try {
      const res = await jarvisClient.mergeSwarmWorkerWorktree(
        activeSwarm.id,
        diffModalWorker.id,
        {
          commit_message: mergeCommitMessage.trim() || null,
          cleanup_worktree: mergeCleanupWorktree,
        }
      );
      setMergeResult(res);
      void refreshActiveSwarm(activeSwarm.id, true);
      if (res.merged) {
        const shortSha = res.commit_sha ? res.commit_sha.slice(0, 8) : null;
        showToast(
          shortSha
            ? `Merged @${diffModalWorker.roster_name} (${shortSha})`
            : `Merged @${diffModalWorker.roster_name} into main workspace`
        );
        if (!mergeCleanupWorktree) {
          void fetchWorkerDiff(activeSwarm.id, diffModalWorker.id);
        } else {
          setDiffData((prev) =>
            prev ? { ...prev, has_changes: false, changed_files: [], stat: "", diff: "" } : prev
          );
        }
      }
    } catch (err) {
      setDiffError(err instanceof Error ? err.message : "Failed to merge worktree");
    } finally {
      setMergingWorktree(false);
    }
  };

  const activeWorkerModelOptions = useMemo(() => {
    const out: string[] = [];
    const seen = new Set<string>();
    const current = activeStageThread?.worker?.model?.trim();
    if (current) {
      seen.add(current);
      out.push(current);
    }
    for (const m of availableModels) {
      const clean = m.trim();
      if (clean && !seen.has(clean)) {
        seen.add(clean);
        out.push(clean);
      }
    }
    return out;
  }, [availableModels, activeStageThread?.worker?.model]);

  const diffLines = useMemo(() => {
    if (!diffData?.diff) return [];
    return diffData.diff.replace(/\r\n/g, "\n").split("\n");
  }, [diffData?.diff]);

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
      setStageView({ kind: "worker", workerId: created.id });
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
      setMentionQuery(null);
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
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to post message");
    } finally {
      setSendingMsg(false);
    }
  };

  // @ mention autocomplete targets for the Shared Board Steer input
  const mentionTargets = useMemo(() => {
    const out: Array<{ handle: string; meta: string; isLead?: boolean }> = [
      { handle: "all", meta: "Wake all agents" },
      { handle: "coordinator", meta: "Lead", isLead: true },
    ];
    for (const w of activeSwarm?.workers ?? []) {
      out.push({
        handle: w.roster_name,
        meta: w.role?.trim() || w.agent_id,
      });
    }
    return out;
  }, [activeSwarm?.workers]);

  const filteredMentions = useMemo(() => {
    if (!mentionQuery) return [];
    const q = mentionQuery.query.toLowerCase();
    return mentionTargets.filter(
      (t) => t.handle.toLowerCase().startsWith(q) || t.handle.toLowerCase().includes(q)
    );
  }, [mentionQuery, mentionTargets]);

  const updateMentionQueryFromInput = useCallback((value: string, cursorPos: number | null) => {
    const pos = cursorPos ?? value.length;
    const prefix = value.slice(0, pos);
    const match = /(^|\s)@([a-zA-Z0-9_-]*)$/.exec(prefix);
    if (match) {
      const start = pos - match[2].length - 1;
      setMentionQuery({ start, query: match[2] });
      setMentionIndex(0);
    } else {
      setMentionQuery(null);
    }
  }, []);

  const applyMentionSelection = useCallback(
    (handle: string) => {
      if (!mentionQuery) {
        insertMentionIntoComposer(handle);
        return;
      }
      const el = composerRef.current;
      const cursorPos = el?.selectionStart ?? composerText.length;
      const before = composerText.slice(0, mentionQuery.start);
      const after = composerText.slice(cursorPos);
      const inserted = `@${handle} `;
      const next = `${before}${inserted}${after}`;
      setComposerText(next);
      setMentionQuery(null);
      setMentionIndex(0);
      window.requestAnimationFrame(() => {
        if (!composerRef.current) return;
        const nextCursor = before.length + inserted.length;
        composerRef.current.focus();
        composerRef.current.setSelectionRange(nextCursor, nextCursor);
      });
    },
    [composerText, insertMentionIntoComposer, mentionQuery]
  );

  const handleComposerChange = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    const val = e.target.value;
    setComposerText(val);
    updateMentionQueryFromInput(val, e.target.selectionStart);
  };

  const handleComposerKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (mentionQuery && filteredMentions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setMentionIndex((prev) => (prev + 1) % filteredMentions.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setMentionIndex((prev) => (prev - 1 + filteredMentions.length) % filteredMentions.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey)) {
        e.preventDefault();
        const picked = filteredMentions[mentionIndex] ?? filteredMentions[0];
        if (picked) applyMentionSelection(picked.handle);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setMentionQuery(null);
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void handlePostSteerMessage();
    }
  };

  const steerPlaceholder = useMemo(() => {
    const firstWorker = activeSwarm?.workers[0]?.roster_name;
    const hint = firstWorker ? `@all, @coordinator, @${firstWorker}` : "@all or @coordinator";
    return `Steer the swarm… type @ to mention ${hint} (Enter to send)`;
  }, [activeSwarm?.workers]);

  const handleQuickSteerActiveTarget = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (!activeSwarm || !activeStageThread || sendingThreadSteer) return;
    const raw = threadSteerText.trim();
    if (!raw) return;
    const mentionTag = `@${activeStageThread.rosterName}`;
    const alreadyMentions =
      raw.toLowerCase().startsWith(mentionTag.toLowerCase()) ||
      raw.toLowerCase().startsWith("@all");
    const content = alreadyMentions ? raw : `${mentionTag} ${raw}`;

    setSendingThreadSteer(true);
    setError(null);
    try {
      const posted = await jarvisClient.postSwarmMessage(activeSwarm.id, {
        sender: "user",
        content,
        kind: "user_steer",
      });
      setThreadSteerText("");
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
      if (activeStageThread.threadId) {
        const targetTid = activeStageThread.threadId;
        window.setTimeout(() => {
          void refreshThreadMessages(targetTid, true);
        }, 350);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to message ${mentionTag}`);
    } finally {
      setSendingThreadSteer(false);
    }
  };

  const handleCopyThreadMsg = async (msgId: string, text: string) => {
    try {
      await navigator.clipboard?.writeText(text);
      setCopiedThreadMsgId(msgId);
      window.setTimeout(() => {
        setCopiedThreadMsgId((prev) => (prev === msgId ? null : prev));
      }, 1400);
    } catch {
      // Clipboard unavailable
    }
  };

  const handleMentionClick = (mention: string) => {
    const clean = mention.replace(/^@/, "").toLowerCase();
    if (clean === "coordinator") {
      setStageView({ kind: "coordinator" });
      return;
    }
    const matched = activeSwarm?.workers.find((w) => w.roster_name.toLowerCase() === clean);
    if (matched) {
      setStageView({ kind: "worker", workerId: matched.id });
    } else {
      insertMentionIntoComposer(mention);
    }
  };

  const folderBasename = activeSwarm?.working_directory
    ? getPathBasename(activeSwarm.working_directory)
    : "";

  return (
    <div className={`swarm-board ${isEmbedded ? "is-embedded" : ""}`}>
      {/* Toolbar: Standalone selector + actions OR quiet single-line embedded status bar */}
      {isEmbedded ? (
        activeSwarm && (
          <div className="swarm-embedded-bar">
            <div className="swarm-inline-stats" aria-label="Swarm mission metrics">
              <span className={`swarm-dot status-${activeSwarmNormStatus}`} aria-hidden="true" />
              <span className={kpis.working > 0 ? "is-working" : ""}>
                {kpis.working} working
              </span>
              {kpis.blocked > 0 && (
                <>
                  <span className="swarm-stat-sep" aria-hidden="true">
                    ·
                  </span>
                  <span className="is-blocked">{kpis.blocked} blocked</span>
                </>
              )}
              <span className="swarm-stat-sep" aria-hidden="true">
                ·
              </span>
              <span className={kpis.done > 0 ? "is-done" : ""}>{kpis.done} done</span>
              <span className="swarm-stat-sep" aria-hidden="true">
                ·
              </span>
              <span>
                {kpis.messages} {kpis.messages === 1 ? "post" : "posts"}
              </span>
              {kpis.worktrees > 0 && (
                <>
                  <span className="swarm-stat-sep" aria-hidden="true">
                    ·
                  </span>
                  <span
                    className="is-worktree"
                    title={`${kpis.worktrees} isolated git worktree${kpis.worktrees === 1 ? "" : "s"}`}
                  >
                    {kpis.worktrees} wt
                  </span>
                </>
              )}
            </div>

            <div className="swarm-toolbar-actions">
              {hasActiveOrBlockedWorker && (
                <button
                  type="button"
                  className="swarm-tb-btn is-stop-all"
                  disabled={stoppingSwarm}
                  onClick={() => void handleStopSwarm()}
                  title="Cancel all active and blocked workers immediately"
                >
                  {stoppingSwarm ? "Stopping…" : "Stop All"}
                </button>
              )}
              {activeSwarmNormStatus === "active" && (
                <button
                  type="button"
                  className="swarm-tb-btn"
                  disabled={updatingStatus}
                  onClick={() => void handleUpdateSwarmStatus("paused")}
                >
                  Pause
                </button>
              )}
              {(activeSwarmNormStatus === "paused" || activeSwarmNormStatus === "completed") && (
                <button
                  type="button"
                  className="swarm-tb-btn"
                  disabled={updatingStatus}
                  onClick={() => void handleUpdateSwarmStatus("active")}
                >
                  Resume
                </button>
              )}
              <button
                type="button"
                className="swarm-icon-btn"
                disabled={loadingDetail}
                onClick={() => void refreshActiveSwarm(activeSwarm.id, false)}
                title="Refresh swarm board"
                aria-label="Refresh swarm board"
              >
                <RefreshIcon spinning={loadingDetail} />
              </button>
            </div>
          </div>
        )
      ) : (
        <div className="swarm-toolbar">
          <div className="swarm-toolbar-left">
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
                    setStageView({ kind: "board" });
                    setGoalExpanded(false);
                    setConfirmDelete(false);
                  }}
                  aria-label="Select swarm"
                >
                  {swarms.map((sw) => (
                    <option key={sw.id} value={sw.id}>
                      {sw.title}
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
              className="btn-primary swarm-new-btn"
              onClick={() => handleOpenLaunchModal()}
              title="Launch a new multi-agent swarm"
            >
              + New
            </button>
          </div>

          {activeSwarm && (
            <div className="swarm-inline-stats" aria-label="Swarm mission metrics">
              <span className={kpis.working > 0 ? "is-working" : ""}>
                {kpis.working} working
              </span>
              {kpis.blocked > 0 && (
                <>
                  <span className="swarm-stat-sep" aria-hidden="true">
                    ·
                  </span>
                  <span className="is-blocked">
                    {kpis.blocked} blocked
                  </span>
                </>
              )}
              <span className="swarm-stat-sep" aria-hidden="true">
                ·
              </span>
              <span className={kpis.done > 0 ? "is-done" : ""}>
                {kpis.done} done
              </span>
              <span className="swarm-stat-sep" aria-hidden="true">
                ·
              </span>
              <span>
                {kpis.messages} {kpis.messages === 1 ? "post" : "posts"}
              </span>
              {kpis.worktrees > 0 && (
                <>
                  <span className="swarm-stat-sep" aria-hidden="true">
                    ·
                  </span>
                  <span
                    className="is-worktree"
                    title={`${kpis.worktrees} isolated git worktree${kpis.worktrees === 1 ? "" : "s"}`}
                  >
                    {kpis.worktrees} wt
                  </span>
                </>
              )}
            </div>
          )}

          {activeSwarm && (
            <div className="swarm-toolbar-actions">
              {hasActiveOrBlockedWorker && (
                <button
                  type="button"
                  className="swarm-tb-btn is-stop-all"
                  disabled={stoppingSwarm}
                  onClick={() => void handleStopSwarm()}
                  title="Cancel all active and blocked workers immediately"
                >
                  {stoppingSwarm ? "Stopping…" : "Stop All"}
                </button>
              )}
              {activeSwarmNormStatus === "active" && (
                <button
                  type="button"
                  className="swarm-tb-btn"
                  disabled={updatingStatus}
                  onClick={() => void handleUpdateSwarmStatus("paused")}
                >
                  Pause
                </button>
              )}
              {(activeSwarmNormStatus === "paused" || activeSwarmNormStatus === "completed") && (
                <button
                  type="button"
                  className="swarm-tb-btn"
                  disabled={updatingStatus}
                  onClick={() => void handleUpdateSwarmStatus("active")}
                >
                  Resume
                </button>
              )}
              {activeSwarmNormStatus !== "completed" && (
                <button
                  type="button"
                  className="swarm-tb-btn"
                  disabled={updatingStatus}
                  onClick={() => void handleUpdateSwarmStatus("completed")}
                >
                  Complete
                </button>
              )}
              {confirmDelete ? (
                <div className="swarm-delete-confirm">
                  <button
                    type="button"
                    className="btn-stop btn-xs"
                    disabled={deleting}
                    onClick={() => void handleDeleteSwarm()}
                  >
                    {deleting ? "Deleting…" : "Confirm"}
                  </button>
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    disabled={deleting}
                    onClick={() => setConfirmDelete(false)}
                  >
                    Cancel
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="swarm-icon-btn is-danger"
                  onClick={() => setConfirmDelete(true)}
                  title="Delete swarm"
                  aria-label="Delete swarm"
                >
                  <TrashIcon />
                </button>
              )}
            </div>
          )}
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

      {/* Main Content: Loading, Empty Hero, or Mission Control Stage */}
      {(loadingList && swarms.length === 0) || (isEmbedded && loadingDetail && !activeSwarm) ? (
        <div className="swarm-empty-hero">
          <p className="muted">Loading swarm board…</p>
        </div>
      ) : !activeSwarm ? (
        isEmbedded ? (
          <div className="swarm-empty-hero">
            <p className="muted">Swarm board is initializing for this mission.</p>
          </div>
        ) : (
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
        )
      ) : (
        <div className={`swarm-layout ${isEmbedded ? "is-embedded" : ""}`}>
          {/* Standalone Left Rail (hidden when embedded inside Missions to keep 2 clean panes) */}
          {!isEmbedded && (
            <aside className="swarm-rail" aria-label="Swarm Navigation and Roster">
            {/* Collapsible Goal Summary Card */}
            <button
              type="button"
              className={`swarm-rail-goal ${goalExpanded ? "is-expanded" : ""}`}
              onClick={() => setGoalExpanded((prev) => !prev)}
              aria-expanded={goalExpanded}
              title={goalExpanded ? "Click to collapse goal" : "Click to expand full goal"}
            >
              <div className="swarm-rail-goal-meta">
                <span className={`swarm-status-pill status-${activeSwarmNormStatus}`}>
                  <span className={`swarm-dot status-${activeSwarmNormStatus}`} />
                  {activeSwarmNormStatus}
                </span>
                {folderBasename && (
                  <span
                    className="swarm-rail-cwd"
                    title={activeSwarm.working_directory ?? undefined}
                  >
                    <FolderIcon />
                    <span className="truncate">{folderBasename}</span>
                  </span>
                )}
              </div>
              <p className={`swarm-rail-goal-text ${goalExpanded ? "is-expanded" : ""}`}>
                {activeSwarm.goal}
              </p>
            </button>

            {/* Primary Nav Row: # Shared Board */}
            <div className="swarm-rail-nav">
              <button
                type="button"
                className={`swarm-nav-item ${stageView.kind === "board" ? "is-active" : ""}`}
                onClick={() => setStageView({ kind: "board" })}
              >
                <span className="swarm-nav-hash" aria-hidden="true">
                  #
                </span>
                <span className="swarm-nav-label">Shared Board</span>
                <span className="swarm-nav-pill">{kpis.messages}</span>
              </button>
            </div>

            {/* Slim Roster List */}
            <div className="swarm-rail-section-head">
              <span>Roster</span>
              <span className="swarm-pane-count">{activeSwarm.workers.length + 1}</span>
            </div>

            <div className="swarm-rail-roster">
              {/* @coordinator slim row */}
              <div
                role="button"
                tabIndex={0}
                className={`swarm-roster-row is-coordinator ${
                  stageView.kind === "coordinator" ? "is-active" : ""
                }`}
                onClick={() => setStageView({ kind: "coordinator" })}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    setStageView({ kind: "coordinator" });
                  }
                }}
              >
                <div className="swarm-roster-row-top">
                  <div className="swarm-roster-row-name">
                    <span className={`swarm-dot status-${activeSwarmNormStatus}`} />
                    <span className="swarm-roster-badge is-coordinator">@coordinator</span>
                  </div>
                  <div className="swarm-roster-row-right">
                    {activeSwarm.coordinator_thread_id &&
                    pendingApprovalThreadIds.has(activeSwarm.coordinator_thread_id) ? (
                      <span className="swarm-compact-badge status-blocked is-pulsing">
                        Approval
                      </span>
                    ) : (
                      <span className="swarm-lead-tag">lead</span>
                    )}
                    {activeSwarm.coordinator_thread_id && (
                      <button
                        type="button"
                        className="swarm-row-ext-btn"
                        title="Open Coordinator in Chat"
                        aria-label="Open Coordinator in Chat"
                        onClick={(e) => {
                          e.stopPropagation();
                          onOpenThread(activeSwarm.coordinator_thread_id!);
                        }}
                      >
                        ↗
                      </button>
                    )}
                  </div>
                </div>
              </div>

              {/* Worker slim 2-line rows */}
              {activeSwarm.workers.map((worker) => {
                const rawStatus = normalizeWorkerStatus(worker.status);
                const hasPendingApproval = pendingApprovalThreadIds.has(worker.thread_id);
                const wStatus = hasPendingApproval ? "blocked" : rawStatus;
                const isSelected =
                  stageView.kind === "worker" && stageView.workerId === worker.id;
                const isWorktree = worker.workspace_mode === "worktree";
                const subtitle = worker.role?.trim() || worker.agent_id;

                return (
                  <button
                    key={worker.id}
                    type="button"
                    className={`swarm-roster-row is-worker status-${wStatus} ${
                      isSelected ? "is-active" : ""
                    }`}
                    onClick={() => setStageView({ kind: "worker", workerId: worker.id })}
                  >
                    <div className="swarm-roster-row-top">
                      <div className="swarm-roster-row-name">
                        <span className={`swarm-dot status-${wStatus}`} />
                        <span className="swarm-roster-badge">@{worker.roster_name}</span>
                      </div>
                      <span
                        className={`swarm-compact-badge status-${wStatus}${
                          wStatus === "blocked" ? " is-pulsing" : ""
                        }`}
                      >
                        {formatWorkerCompactStatus(wStatus)}
                      </span>
                    </div>
                    <div className="swarm-roster-row-sub">
                      <span className="swarm-roster-role truncate" title={subtitle}>
                        {subtitle}
                      </span>
                      {isWorktree && (
                        <span
                          className="swarm-wt-badge"
                          title={worker.worktree_path || "Isolated git worktree"}
                        >
                          wt
                        </span>
                      )}
                    </div>
                  </button>
                );
              })}

              {activeSwarm.workers.length === 0 && (
                <div className="swarm-rail-empty">
                  No workers recruited yet. Coordinator can auto-plan or add one below.
                </div>
              )}
            </div>

            {/* Pinned Bottom "+ Add Worker" button */}
            <div className="swarm-rail-footer">
              <button
                type="button"
                className="swarm-add-worker-trigger"
                onClick={() => {
                  setError(null);
                  setAddWorkerOpen(true);
                }}
              >
                + Add Worker
              </button>
            </div>
          </aside>
          )}

          {/* WIDE MAIN STAGE: 100% width in embedded mode, Mode A = Shared Board, Mode B = Thread */}
          <section className="swarm-stage" aria-label="Swarm Main Stage">
            {/* Compact Horizontal Roster Strip (replaces nested left sidebar in embedded mode) */}
            {isEmbedded && (
              <div className="swarm-roster-strip" role="navigation" aria-label="Swarm Roster">
                <div className="swarm-roster-strip-scroll">
                  <button
                    type="button"
                    className={`swarm-roster-pill is-board ${
                      stageView.kind === "board" ? "is-active" : ""
                    }`}
                    onClick={() => setStageView({ kind: "board" })}
                  >
                    <span className="swarm-roster-pill-hash" aria-hidden="true">
                      #
                    </span>
                    <span>Shared Board</span>
                    <span className="swarm-roster-pill-count">{kpis.messages}</span>
                  </button>

                  <span className="swarm-roster-strip-sep" aria-hidden="true" />

                  <button
                    type="button"
                    className={`swarm-roster-pill is-coordinator ${
                      stageView.kind === "coordinator" ? "is-active" : ""
                    }`}
                    onClick={() => setStageView({ kind: "coordinator" })}
                    title="Inspect @coordinator thread"
                  >
                    <span className={`swarm-dot status-${activeSwarmNormStatus}`} />
                    <span className="swarm-roster-pill-handle">@coordinator</span>
                    {activeSwarm.coordinator_thread_id &&
                    pendingApprovalThreadIds.has(activeSwarm.coordinator_thread_id) ? (
                      <span className="swarm-compact-badge status-blocked is-pulsing">
                        Approval
                      </span>
                    ) : (
                      <span className="swarm-lead-tag">LEAD</span>
                    )}
                  </button>

                  {activeSwarm.workers.map((worker) => {
                    const rawStatus = normalizeWorkerStatus(worker.status);
                    const hasPendingApproval = pendingApprovalThreadIds.has(worker.thread_id);
                    const wStatus = hasPendingApproval ? "blocked" : rawStatus;
                    const isSelected =
                      stageView.kind === "worker" && stageView.workerId === worker.id;
                    const isWorktree = worker.workspace_mode === "worktree";
                    const titleParts = [
                      `@${worker.roster_name}`,
                      worker.role?.trim() || worker.agent_id,
                      formatWorkerCompactStatus(wStatus),
                    ];
                    return (
                      <button
                        key={worker.id}
                        type="button"
                        className={`swarm-roster-pill status-${wStatus} ${
                          isSelected ? "is-active" : ""
                        }`}
                        onClick={() => setStageView({ kind: "worker", workerId: worker.id })}
                        title={titleParts.join(" · ")}
                      >
                        <span className={`swarm-dot status-${wStatus}`} />
                        <span className="swarm-roster-pill-handle">@{worker.roster_name}</span>
                        {(wStatus === "working" ||
                          wStatus === "blocked" ||
                          wStatus === "error") && (
                          <span
                            className={`swarm-compact-badge status-${wStatus}${
                              wStatus === "blocked" ? " is-pulsing" : ""
                            }`}
                          >
                            {formatWorkerCompactStatus(wStatus)}
                          </span>
                        )}
                        {isWorktree && (
                          <span
                            className="swarm-wt-badge"
                            title={worker.worktree_path || "Isolated git worktree"}
                          >
                            wt
                          </span>
                        )}
                      </button>
                    );
                  })}
                </div>

                <button
                  type="button"
                  className="swarm-roster-add-pill"
                  onClick={() => {
                    setError(null);
                    setAddWorkerOpen(true);
                  }}
                  title="Recruit another worker into this swarm"
                >
                  + Worker
                </button>
              </div>
            )}
            {swarmPendingApprovals.length > 0 && (
              <div
                className="swarm-approvals-banner"
                role="region"
                aria-label="Swarm worker approvals required"
              >
                <div className="swarm-approvals-banner-head">
                  <span className="swarm-dot status-blocked" aria-hidden="true" />
                  <span className="swarm-approvals-banner-title">
                    Approval Required ({swarmPendingApprovals.length})
                  </span>
                </div>
                <div className="swarm-approvals-list">
                  {swarmPendingApprovals.map((approval) => {
                    const targetRoster =
                      rosterNameByThreadId.get(approval.thread_id) ?? approval.agent_id;
                    const busy = decidingApprovalId === approval.id;
                    const detailText = summarizeApprovalDetail(approval);
                    return (
                      <div key={approval.id} className="swarm-approval-row">
                        <div className="swarm-approval-info">
                          <button
                            type="button"
                            className="swarm-approval-worker"
                            onClick={() => handleMentionClick(targetRoster)}
                            title={`Inspect @${targetRoster}`}
                          >
                            @{targetRoster}
                          </button>
                          <code className="swarm-approval-tool">{approval.tool_name}</code>
                          <span className="swarm-approval-summary truncate" title={detailText}>
                            {detailText}
                          </span>
                        </div>
                        <div className="swarm-approval-actions">
                          {onOpenApprovals ? (
                            <button
                              type="button"
                              className="swarm-approval-btn is-approve"
                              onClick={onOpenApprovals}
                            >
                              Review in Activity →
                            </button>
                          ) : (
                            <>
                              <button
                                type="button"
                                className="swarm-approval-btn is-approve"
                                disabled={Boolean(decidingApprovalId)}
                                onClick={() =>
                                  void handleSwarmApprovalDecision(approval, {
                                    approved: true,
                                    scope: "once",
                                  })
                                }
                              >
                                {busy ? "…" : "Approve Once"}
                              </button>
                              <button
                                type="button"
                                className="swarm-approval-btn is-session"
                                disabled={Boolean(decidingApprovalId)}
                                onClick={() =>
                                  void handleSwarmApprovalDecision(approval, {
                                    approved: true,
                                    scope: "session",
                                  })
                                }
                              >
                                Allow Session
                              </button>
                              <button
                                type="button"
                                className="swarm-approval-btn is-deny"
                                disabled={Boolean(decidingApprovalId)}
                                onClick={() =>
                                  void handleSwarmApprovalDecision(approval, {
                                    approved: false,
                                    note: "Denied from Swarm Board",
                                  })
                                }
                              >
                                Deny
                              </button>
                            </>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            )}
            {toastMessage && (
              <div className="swarm-inline-toast" role="status" aria-live="polite">
                <span className="swarm-inline-toast-dot" aria-hidden="true" />
                <span>{toastMessage}</span>
                <button
                  type="button"
                  className="swarm-inline-toast-close"
                  onClick={() => setToastMessage(null)}
                  aria-label="Dismiss notification"
                >
                  ✕
                </button>
              </div>
            )}
            {stageView.kind === "board" || !activeStageThread ? (
              <>
                {/* Slim Shared Board Stage Header (standalone only; embedded shows # Shared Board in Roster strip) */}
                {!isEmbedded && (
                  <div className="swarm-stage-head">
                    <div className="swarm-stage-head-left">
                      <span className="swarm-stage-hash" aria-hidden="true">
                        #
                      </span>
                      <h2 className="swarm-stage-title">Shared Board</h2>
                      <span className="swarm-pane-count">{messages.length}</span>
                    </div>
                    <div className="swarm-stage-head-right">
                      <button
                        type="button"
                        className="swarm-icon-btn"
                        disabled={loadingDetail}
                        onClick={() => void refreshActiveSwarm(activeSwarm.id, false)}
                        title="Refresh swarm board"
                        aria-label="Refresh swarm board"
                      >
                        <RefreshIcon spinning={loadingDetail} />
                      </button>
                    </div>
                  </div>
                )}

                {/* Spacious #seq-ordered Message Feed */}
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
                    <div className="swarm-feed-inner">
                      {messages.map((msg) => {
                        const senderLower = msg.sender.toLowerCase();
                        const isCoord = senderLower === "coordinator";
                        const isUser = senderLower === "user";
                        const kindNorm = msg.kind.toLowerCase();
                        const eventTag = getBoardEventTag(msg.content);
                        const mentions = extractMentions(msg);

                        return (
                          <article
                            key={msg.id}
                            className={`swarm-msg-card sender-${
                              isUser ? "user" : isCoord ? "coordinator" : "worker"
                            } kind-${kindNorm}${eventTag ? ` event-${eventTag}` : ""}`}
                          >
                            <div className="swarm-msg-header">
                              <div className="swarm-msg-meta-left">
                                <span className="swarm-seq-pill">#{msg.seq}</span>
                                <span
                                  className={`swarm-sender-pill ${
                                    isCoord ? "is-coordinator" : isUser ? "is-user" : ""
                                  }${eventTag ? ` is-${eventTag}` : ""}`}
                                >
                                  {isUser ? "user" : `@${msg.sender.replace(/^@/, "")}`}
                                </span>
                                <span
                                  className={`swarm-kind-pill ${
                                    eventTag ? `kind-${eventTag}` : `kind-${kindNorm}`
                                  }`}
                                >
                                  {eventTag ?? formatKindLabel(msg.kind)}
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
                                    title={`Open or ping @${m}`}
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
                        <div className="swarm-stage-empty">
                          The shared board is ready. Post a message below with{" "}
                          <code>@all</code>, <code>@coordinator</code>, or <code>@worker</code> to
                          wake agents and steer execution.
                        </div>
                      )}
                    </div>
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

                {/* Clean Full-Width Bottom Steer Bar with @ Mention Autocomplete */}
                <form
                  className="swarm-composer"
                  onSubmit={(e) => void handlePostSteerMessage(e)}
                >
                  <div className="swarm-composer-inner">
                    {mentionQuery && filteredMentions.length > 0 && (
                      <div
                        className="swarm-mention-popover"
                        role="listbox"
                        aria-label="Mention target"
                      >
                        {filteredMentions.map((item, idx) => (
                          <button
                            key={item.handle}
                            type="button"
                            role="option"
                            aria-selected={idx === mentionIndex}
                            className={`swarm-mention-option ${
                              idx === mentionIndex ? "is-active" : ""
                            }`}
                            onMouseDown={(e) => {
                              e.preventDefault();
                              applyMentionSelection(item.handle);
                            }}
                            onMouseEnter={() => setMentionIndex(idx)}
                          >
                            <span
                              className={`swarm-mention-option-handle ${
                                item.isLead ? "is-coordinator" : ""
                              }`}
                            >
                              @{item.handle}
                            </span>
                            <span className="swarm-mention-option-meta truncate">
                              {item.meta}
                            </span>
                          </button>
                        ))}
                      </div>
                    )}

                    <div className="swarm-composer-row">
                      <textarea
                        ref={composerRef}
                        className="swarm-composer-input"
                        value={composerText}
                        onChange={handleComposerChange}
                        onKeyDown={handleComposerKeyDown}
                        onBlur={() => {
                          window.setTimeout(() => setMentionQuery(null), 120);
                        }}
                        placeholder={steerPlaceholder}
                        rows={1}
                      />
                      <button
                        type="submit"
                        className="swarm-send-btn"
                        disabled={sendingMsg || !composerText.trim()}
                      >
                        {sendingMsg ? "Sending…" : "Steer"}
                      </button>
                    </div>
                  </div>
                </form>
              </>
            ) : (
              <>
                {/* Mode B: Worker or Coordinator Full-Width Thread View Header (42px) */}
                <div className="swarm-stage-head is-thread">
                  <div className="swarm-stage-head-left">
                    <button
                      type="button"
                      className="swarm-back-btn"
                      onClick={() => setStageView({ kind: "board" })}
                    >
                      ← Board
                    </button>
                    <span className="swarm-head-divider" aria-hidden="true" />
                    <span className={`swarm-dot status-${activeStageThread.status}`} />
                    <span
                      className={`swarm-roster-badge ${
                        activeStageThread.kind === "coordinator" ? "is-coordinator" : ""
                      }`}
                    >
                      @{activeStageThread.rosterName}
                    </span>
                    {activeStageThread.role && (
                      <span
                        className="swarm-stage-role truncate"
                        title={activeStageThread.role}
                      >
                        {activeStageThread.role}
                      </span>
                    )}
                    <div className="swarm-stage-pills">
                      {activeStageThread.kind === "coordinator" ? (
                        <span className="swarm-chip chip-agent">lead</span>
                      ) : (
                        <>
                          {activeStageThread.agentId && (
                            <span
                              className="swarm-chip chip-agent"
                              title={`Agent: ${activeStageThread.agentId}`}
                            >
                              {activeStageThread.agentId}
                            </span>
                          )}
                          {activeStageThread.worker && (
                            <div className="swarm-model-select-wrap">
                              <select
                                className="swarm-model-select"
                                value={activeStageThread.worker.model?.trim() ?? ""}
                                disabled={
                                  switchingModelWorkerId === activeStageThread.worker.id ||
                                  activeWorkerModelOptions.length === 0
                                }
                                onChange={(e) =>
                                  void handleSwitchWorkerModel(
                                    activeStageThread.worker!,
                                    e.target.value
                                  )
                                }
                                aria-label={`Switch model for @${activeStageThread.rosterName}`}
                                title={
                                  activeStageThread.worker.model
                                    ? `Live model override: ${activeStageThread.worker.model}`
                                    : "Switch worker model live"
                                }
                              >
                                {!activeStageThread.worker.model?.trim() && (
                                  <option value="">Inherit default</option>
                                )}
                                {activeWorkerModelOptions.map((m) => (
                                  <option key={m} value={m}>
                                    {m}
                                  </option>
                                ))}
                              </select>
                              <span className="swarm-model-select-caret" aria-hidden="true">
                                ▾
                              </span>
                            </div>
                          )}
                          {activeStageThread.isWorktree && (
                            <span
                              className="swarm-chip chip-worktree"
                              title={activeStageThread.worktreePath || "Isolated git worktree"}
                            >
                              wt
                            </span>
                          )}
                        </>
                      )}
                      <span className={`swarm-status-pill status-${activeStageThread.status}`}>
                        {activeStageThread.status}
                      </span>
                    </div>
                  </div>

                  <div className="swarm-stage-head-right">
                    {activeStageThread.worker &&
                      activeStageThread.worker.workspace_mode === "worktree" &&
                      Boolean(activeStageThread.worker.worktree_path) && (
                        <button
                          type="button"
                          className="swarm-mini-btn is-diff-merge"
                          onClick={() => handleOpenDiffModal(activeStageThread.worker!)}
                          title={`Inspect diff and merge @${activeStageThread.rosterName} worktree`}
                        >
                          <GitDiffIcon />
                          <span>Diff / Merge</span>
                        </button>
                      )}
                    {activeStageThread.worker &&
                      (activeStageThread.status === "error" ||
                        activeStageThread.status === "stopped") && (
                        <button
                          type="button"
                          className="swarm-mini-btn is-retry"
                          disabled={retryingWorkerId === activeStageThread.worker.id}
                          onClick={() => void handleRetryWorker(activeStageThread.worker!)}
                          title={
                            activeStageThread.status === "error"
                              ? `Retry @${activeStageThread.rosterName}`
                              : `Resume @${activeStageThread.rosterName}`
                          }
                        >
                          {retryingWorkerId === activeStageThread.worker.id
                            ? "Restarting…"
                            : activeStageThread.status === "error"
                              ? "Retry"
                              : "Resume"}
                        </button>
                      )}
                    {activeStageThread.worker &&
                      (activeStageThread.isWorking || activeStageThread.status === "blocked") && (
                        <button
                          type="button"
                          className="swarm-mini-btn is-stop"
                          disabled={stoppingWorkerId === activeStageThread.worker.id}
                          onClick={() => void handleStopWorker(activeStageThread.worker!)}
                        >
                          {stoppingWorkerId === activeStageThread.worker.id ? "Stopping…" : "Stop"}
                        </button>
                      )}
                    <button
                      type="button"
                      className="swarm-icon-btn"
                      disabled={threadLoading}
                      onClick={() => {
                        void refreshActiveSwarm(activeSwarm.id, true);
                        if (activeStageThread.threadId) {
                          void refreshThreadMessages(activeStageThread.threadId, false);
                        }
                      }}
                      title={`Refresh @${activeStageThread.rosterName} thread`}
                      aria-label={`Refresh @${activeStageThread.rosterName} thread`}
                    >
                      <RefreshIcon spinning={threadLoading} />
                    </button>
                    {activeStageThread.threadId && (
                      <button
                        type="button"
                        className="swarm-open-chat-btn"
                        onClick={() => onOpenThread(activeStageThread.threadId!)}
                        title={`Open @${activeStageThread.rosterName} in full Chat view`}
                      >
                        Open in Chat ↗
                      </button>
                    )}
                  </div>
                </div>

                {/* Full-Width Thread Conversation Stream */}
                <div ref={threadFeedRef} className="swarm-thread-scroll">
                  <div className="swarm-thread-inner">
                    {!activeStageThread.threadId ? (
                      <div className="swarm-stage-empty">
                        No thread started for <code>@{activeStageThread.rosterName}</code> yet.
                        Send a quick steer message below to wake them immediately.
                      </div>
                    ) : threadLoading && threadMessages.length === 0 ? (
                      <div className="swarm-stage-empty">
                        Loading <code>@{activeStageThread.rosterName}</code> thread…
                      </div>
                    ) : threadSegments.length === 0 && !activeStageThread.isWorking ? (
                      <div className="swarm-stage-empty">
                        No messages in <code>@{activeStageThread.rosterName}</code>&apos;s thread
                        yet. Send a quick steer message below to wake them immediately.
                      </div>
                    ) : (
                      <div className="unified-thread-stream">
                        {threadSegments.map((seg) => {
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
                                collapseThreshold={420}
                              />
                            );
                          }

                          const timeLabel = formatClockTime(m.created_at);
                          return (
                            <article key={m.id} className="mc-assistant-turn">
                              <div className="mc-assistant-head">
                                <AssistantHexBadge />
                                <span className="thread-speaker-pill">
                                  @{activeStageThread.rosterName}
                                </span>
                                {activeStageThread.model && (
                                  <span
                                    className="thread-model-pill"
                                    title={activeStageThread.model}
                                  >
                                    {activeStageThread.model}
                                  </span>
                                )}
                                {timeLabel && <span className="mc-turn-time">{timeLabel}</span>}
                                {m.content && (
                                  <button
                                    type="button"
                                    className="mc-copy-btn"
                                    title="Copy response markdown"
                                    onClick={() => void handleCopyThreadMsg(m.id, m.content)}
                                  >
                                    {copiedThreadMsgId === m.id ? "Copied" : "Copy"}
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

                        {activeStageThread.isWorking && (
                          <article className="mc-assistant-turn msg-streaming" aria-live="polite">
                            <div className="mc-assistant-head">
                              <AssistantHexBadge streaming />
                              <span className="thread-speaker-pill">
                                @{activeStageThread.rosterName}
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
                </div>

                {/* Clean Full-Width Bottom Quick Steer Bar */}
                <form
                  className="swarm-composer"
                  onSubmit={(e) => void handleQuickSteerActiveTarget(e)}
                >
                  <div className="swarm-composer-inner">
                    <div className="swarm-composer-row">
                      <textarea
                        className="swarm-composer-input"
                        value={threadSteerText}
                        onChange={(e) => setThreadSteerText(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && !e.shiftKey) {
                            e.preventDefault();
                            void handleQuickSteerActiveTarget();
                          }
                        }}
                        placeholder={`Quick steer @${activeStageThread.rosterName}… (Enter to send, Shift+Enter for newline)`}
                        rows={1}
                        aria-label={`Quick steer @${activeStageThread.rosterName}`}
                      />
                      <button
                        type="submit"
                        className="swarm-send-btn"
                        disabled={sendingThreadSteer || !threadSteerText.trim()}
                      >
                        {sendingThreadSteer ? "Sending…" : "Steer"}
                      </button>
                    </div>
                  </div>
                </form>
              </>
            )}
          </section>
        </div>
      )}

      {/* Worktree Diff & Merge Modal */}
      {diffModalWorker && activeSwarm && (
        <div
          className="swarm-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={`Worktree Diff and Merge for @${diffModalWorker.roster_name}`}
          onClick={(e) => {
            if (e.target === e.currentTarget && !mergingWorktree) {
              setDiffModalWorker(null);
            }
          }}
        >
          <div className="swarm-modal swarm-modal-diff">
            <div className="swarm-modal-head">
              <div className="swarm-diff-modal-title-wrap">
                <div className="swarm-diff-modal-title-row">
                  <h3 className="swarm-modal-title">
                    Worktree Diff &amp; Merge — <code>@{diffModalWorker.roster_name}</code>
                  </h3>
                  {diffData && (
                    <span className="swarm-pane-count">
                      {diffData.changed_files.length}{" "}
                      {diffData.changed_files.length === 1 ? "file" : "files"}
                    </span>
                  )}
                </div>
                <p
                  className="swarm-modal-sub swarm-diff-path truncate"
                  title={diffData?.worktree_path || diffModalWorker.worktree_path || undefined}
                >
                  {diffData?.worktree_path || diffModalWorker.worktree_path}
                </p>
              </div>
              <div className="swarm-diff-head-actions">
                <button
                  type="button"
                  className="swarm-icon-btn"
                  disabled={diffLoading || mergingWorktree}
                  onClick={() => void fetchWorkerDiff(activeSwarm.id, diffModalWorker.id)}
                  title="Refresh worktree diff"
                  aria-label="Refresh worktree diff"
                >
                  <RefreshIcon spinning={diffLoading} />
                </button>
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  disabled={mergingWorktree}
                  onClick={() => setDiffModalWorker(null)}
                >
                  ✕
                </button>
              </div>
            </div>

            <div className="swarm-modal-body swarm-diff-modal-body">
              {diffError && (
                <div className="swarm-error-banner" role="alert">
                  <span>{diffError}</span>
                </div>
              )}

              {mergeResult && (
                <div
                  className={`swarm-merge-feedback ${
                    mergeResult.merged ? "is-success" : "is-conflict"
                  }`}
                  role="status"
                >
                  <div className="swarm-merge-feedback-head">
                    <strong>
                      {mergeResult.merged
                        ? mergeResult.commit_sha
                          ? `Merged commit ${mergeResult.commit_sha.slice(0, 10)}`
                          : "Merged into Main Workspace"
                        : "Merge Blocked by Conflicts"}
                    </strong>
                  </div>
                  {mergeResult.summary && (
                    <p className="swarm-merge-feedback-summary">{mergeResult.summary}</p>
                  )}
                  {mergeResult.conflicts.length > 0 && (
                    <ul className="swarm-conflict-list">
                      {mergeResult.conflicts.map((file) => (
                        <li key={file}>
                          <code>{file}</code>
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              )}

              {diffLoading && !diffData ? (
                <div className="swarm-diff-empty">Inspecting worktree changes…</div>
              ) : diffData ? (
                <>
                  {diffData.changed_files.length > 0 && (
                    <div className="swarm-diff-section">
                      <div className="swarm-diff-section-label">
                        Changed Files ({diffData.changed_files.length})
                      </div>
                      <div className="swarm-diff-files-row">
                        {diffData.changed_files.map((file) => (
                          <span key={file} className="swarm-diff-file-chip" title={file}>
                            {file}
                          </span>
                        ))}
                      </div>
                    </div>
                  )}

                  {diffData.stat.trim().length > 0 && (
                    <div className="swarm-diff-section">
                      <div className="swarm-diff-section-label">Summary</div>
                      <pre className="swarm-diff-stat">{diffData.stat.trim()}</pre>
                    </div>
                  )}

                  {diffData.has_changes || diffLines.length > 0 ? (
                    <div className="swarm-diff-section swarm-diff-viewer-section">
                      <div className="swarm-diff-section-label">Unified Diff</div>
                      <div className="swarm-diff-viewer" role="region" aria-label="Unified diff">
                        {diffLines.map((line, idx) => (
                          <div
                            key={idx}
                            className={`swarm-diff-line is-${classifyDiffLine(line)}`}
                          >
                            {line || " "}
                          </div>
                        ))}
                      </div>
                    </div>
                  ) : (
                    <div className="swarm-diff-empty">
                      No uncommitted or unmerged changes in this worktree.
                    </div>
                  )}

                  {diffData.has_changes && (
                    <form
                      id="swarm-merge-worktree-form"
                      className="swarm-merge-controls"
                      onSubmit={(e) => void handleMergeWorktree(e)}
                    >
                      <div className="swarm-form-field">
                        <label className="swarm-form-label" htmlFor="swarm-merge-commit-msg">
                          <span>Commit message (optional)</span>
                        </label>
                        <input
                          id="swarm-merge-commit-msg"
                          type="text"
                          className="swarm-input"
                          value={mergeCommitMessage}
                          onChange={(e) => setMergeCommitMessage(e.target.value)}
                          placeholder={`Merge @${diffModalWorker.roster_name} worktree changes`}
                          disabled={mergingWorktree}
                        />
                      </div>
                      <label className="swarm-toggle-row swarm-merge-cleanup-row">
                        <input
                          type="checkbox"
                          checked={mergeCleanupWorktree}
                          onChange={(e) => setMergeCleanupWorktree(e.target.checked)}
                          disabled={mergingWorktree}
                        />
                        <div>
                          <div className="swarm-toggle-title">Remove worktree after merge</div>
                          <div className="swarm-toggle-desc">
                            Clean up the isolated git worktree directory once merged.
                          </div>
                        </div>
                      </label>
                    </form>
                  )}
                </>
              ) : null}
            </div>

            <div className="swarm-modal-foot">
              <button
                type="button"
                className="btn-ghost"
                disabled={mergingWorktree}
                onClick={() => setDiffModalWorker(null)}
              >
                Close
              </button>
              {diffData?.has_changes && (
                <button
                  type="submit"
                  form="swarm-merge-worktree-form"
                  className="btn-primary"
                  disabled={mergingWorktree || diffLoading}
                >
                  {mergingWorktree ? "Merging…" : "Merge into Main Workspace"}
                </button>
              )}
            </div>
          </div>
        </div>
      )}

      {/* Compact Recruit Worker Modal */}
      {addWorkerOpen && activeSwarm && (
        <div
          className="swarm-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="Add Worker to Swarm"
          onClick={(e) => {
            if (e.target === e.currentTarget && !addingWorker) setAddWorkerOpen(false);
          }}
        >
          <form
            className="swarm-modal swarm-modal-compact"
            onSubmit={(e) => void handleAddWorkerSubmit(e)}
          >
            <div className="swarm-modal-head">
              <div>
                <h3 className="swarm-modal-title">Add Worker</h3>
                <p className="swarm-modal-sub">
                  Recruit a specialist into <strong>{activeSwarm.title}</strong>.
                </p>
              </div>
              <button
                type="button"
                className="btn-ghost btn-xs"
                disabled={addingWorker}
                onClick={() => setAddWorkerOpen(false)}
              >
                ✕
              </button>
            </div>

            <div className="swarm-modal-body">
              <div className="swarm-field-grid-2">
                <div className="swarm-form-field">
                  <label className="swarm-form-label" htmlFor="add-worker-name">
                    <span>Roster Name *</span>
                  </label>
                  <input
                    id="add-worker-name"
                    type="text"
                    className="swarm-input"
                    value={newWorkerName}
                    onChange={(e) => setNewWorkerName(e.target.value)}
                    placeholder="e.g. verifier"
                    required
                    autoFocus
                  />
                </div>
                <div className="swarm-form-field">
                  <label className="swarm-form-label" htmlFor="add-worker-agent">
                    <span>Agent</span>
                  </label>
                  <select
                    id="add-worker-agent"
                    className="swarm-select-input"
                    value={newWorkerAgentId}
                    onChange={(e) => setNewWorkerAgentId(e.target.value)}
                  >
                    {agentOptions.map((opt) => (
                      <option key={opt.id} value={opt.id}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div className="swarm-field-grid-2">
                <div className="swarm-form-field">
                  <label className="swarm-form-label" htmlFor="add-worker-role">
                    <span>Role</span>
                  </label>
                  <input
                    id="add-worker-role"
                    type="text"
                    className="swarm-input"
                    value={newWorkerRole}
                    onChange={(e) => setNewWorkerRole(e.target.value)}
                    placeholder="e.g. Security Triage"
                  />
                </div>
                <div className="swarm-form-field">
                  <label className="swarm-form-label" htmlFor="add-worker-ws">
                    <span>Workspace</span>
                  </label>
                  <select
                    id="add-worker-ws"
                    className="swarm-select-input"
                    value={newWorkerWorkspaceMode}
                    onChange={(e) =>
                      setNewWorkerWorkspaceMode(e.target.value as SwarmWorkspaceMode)
                    }
                  >
                    <option value="inherit">Shared workspace</option>
                    <option value="worktree">Isolated worktree</option>
                  </select>
                </div>
              </div>

              {availableModels.length > 0 && (
                <div className="swarm-form-field">
                  <label className="swarm-form-label" htmlFor="add-worker-model">
                    <span>Model Override</span>
                  </label>
                  <select
                    id="add-worker-model"
                    className="swarm-select-input"
                    value={newWorkerModel}
                    onChange={(e) => setNewWorkerModel(e.target.value)}
                  >
                    <option value="">Default model</option>
                    {availableModels.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                </div>
              )}

              <div className="swarm-form-field">
                <label className="swarm-form-label" htmlFor="add-worker-brief">
                  <span>Initial Brief (optional)</span>
                </label>
                <textarea
                  id="add-worker-brief"
                  className="swarm-textarea"
                  value={newWorkerBrief}
                  onChange={(e) => setNewWorkerBrief(e.target.value)}
                  placeholder="Optional task assignment — wakes worker immediately"
                  rows={3}
                />
              </div>
            </div>

            <div className="swarm-modal-foot">
              <button
                type="button"
                className="btn-ghost"
                disabled={addingWorker}
                onClick={() => setAddWorkerOpen(false)}
              >
                Cancel
              </button>
              <button
                type="submit"
                className="btn-primary"
                disabled={addingWorker || !sanitizeRosterName(newWorkerName)}
              >
                {addingWorker ? "Recruiting…" : "Add Worker"}
              </button>
            </div>
          </form>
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
