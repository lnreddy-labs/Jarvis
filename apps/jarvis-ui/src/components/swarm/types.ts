import type { ApprovalDecisionPayload } from "../../lib/client";
import type {
  AgentSummary,
  ApprovalRecord,
  MessageRecord,
  SwarmMessageRecord,
  SwarmRecord,
  SwarmWorkerRecord,
  SwarmWorkspaceMode,
} from "../../types/jarvis";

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

export type StageView =
  | { kind: "board" }
  | { kind: "graph" }
  | { kind: "coordinator" }
  | { kind: "worker"; workerId: string };

export type NormalizedSwarmStatus = "active" | "paused" | "completed" | "failed";

export type NormalizedWorkerStatus =
  | "working"
  | "blocked"
  | "waiting"
  | "done"
  | "error"
  | "stopped";

export type BoardEventTag = "watchdog" | "merge" | "recovery" | "stopped" | "approval" | null;

export type DiffLineKind = "file" | "meta" | "hunk" | "add" | "del" | "ctx";

export type WorkerStreamSegment =
  | { kind: "message"; message: MessageRecord }
  | { kind: "tool-group"; id: string; tools: MessageRecord[] };

export interface ActiveStageThread {
  kind: "coordinator" | "worker";
  key: string;
  threadId: string | null;
  rosterName: string;
  role: string;
  agentId: string | null;
  model: string | null;
  worktreePath: string | null;
  isWorktree: boolean;
  status: NormalizedSwarmStatus | NormalizedWorkerStatus;
  isWorking: boolean;
  worker: SwarmWorkerRecord | null;
}

export interface SwarmKpis {
  working: number;
  blocked: number;
  waiting: number;
  done: number;
  messages: number;
  worktrees: number;
}

export interface AgentOption {
  id: string;
  label: string;
}

export interface MentionTarget {
  handle: string;
  meta: string;
  isLead?: boolean;
}

export interface WorkerDraft {
  key: string;
  roster_name: string;
  agent_id: string;
  role: string;
  model: string;
  workspace_mode: SwarmWorkspaceMode;
  brief: string;
}

export interface SwarmPreset {
  label: string;
  title: string;
  goal: string;
}

export const SWARM_PRESETS: SwarmPreset[] = [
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

export function isTaskCompleteToolMsg(m: MessageRecord): boolean {
  if (m.role !== "tool") return false;
  const name = (m.tool_name || "").replace(/^tool\./, "").toLowerCase();
  return name === "task_complete";
}

export function groupWorkerMessages(messages: MessageRecord[]): WorkerStreamSegment[] {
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

export function sanitizeRosterName(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/^@+/, "")
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 24);
}

export function getPathBasename(rawPath: string): string {
  const cleaned = rawPath.trim().replace(/[\\/]+$/, "");
  if (!cleaned) return "";
  const parts = cleaned.split(/[\\/]/);
  return parts[parts.length - 1] || cleaned;
}

export function formatClockTime(iso: string): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  return new Date(ts).toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function normalizeSwarmStatus(status: string): NormalizedSwarmStatus {
  const s = status.toLowerCase();
  if (s === "paused") return "paused";
  if (s === "completed") return "completed";
  if (s === "failed") return "failed";
  return "active";
}

export function normalizeWorkerStatus(status: string): NormalizedWorkerStatus {
  const s = status.toLowerCase();
  if (s === "working") return "working";
  if (s === "blocked") return "blocked";
  if (s === "done") return "done";
  if (s === "error") return "error";
  if (s === "stopped") return "stopped";
  return "waiting";
}

export function formatWorkerCompactStatus(status: NormalizedWorkerStatus): string {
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

export function extractMentions(msg: SwarmMessageRecord): string[] {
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

export function formatKindLabel(kind: string): string {
  const k = kind.toLowerCase();
  if (k === "user_steer") return "steer";
  if (k === "brief") return "brief";
  if (k === "done") return "done";
  if (k === "review") return "review";
  return "update";
}

export function getBoardEventTag(content: string): BoardEventTag {
  const trimmed = content.trimStart();
  if (/^\[watchdog\]/i.test(trimmed)) return "watchdog";
  if (/^\[merge\]/i.test(trimmed)) return "merge";
  if (/^\[recovery\]/i.test(trimmed)) return "recovery";
  if (/^\[stopped\]/i.test(trimmed)) return "stopped";
  if (/^\[approval\]/i.test(trimmed)) return "approval";
  return null;
}

export function summarizeApprovalDetail(approval: ApprovalRecord): string {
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

export function classifyDiffLine(line: string): DiffLineKind {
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

export function createEmptyDraft(index: number): WorkerDraft {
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
