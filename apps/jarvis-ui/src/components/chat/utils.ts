import type {
  MessageRecord,
  SwarmRecord,
  ThreadAgentMode,
  ThreadPermissionMode,
  ThreadRecord,
} from "../../types/jarvis";
import type { LinkedSwarmMeta, StreamSegment } from "./types";

export const MAX_ATTACHMENTS = 10;

export const DEFAULT_HARNESS_TOOLS = [
  "powershell",
  "view",
  "create",
  "edit",
  "glob",
  "grep",
  "web_fetch",
  "task",
  "skill",
];

export const AGENT_MODE_OPTIONS: Array<{
  value: ThreadAgentMode;
  label: string;
  desc: string;
}> = [
  { value: "interactive", label: "Interactive", desc: "Turn-by-turn conversation" },
  { value: "plan", label: "Plan", desc: "Propose a plan before making edits" },
  { value: "autopilot", label: "Autopilot", desc: "Continue autonomously until done" },
];

export const PERMISSION_MODE_OPTIONS: Array<{
  value: ThreadPermissionMode;
  label: string;
  desc: string;
}> = [
  { value: "manual", label: "Ask", desc: "Approve shell, writes, and MCP actions" },
  { value: "assisted", label: "Assisted", desc: "Auto-approve safe reads, ask on risky ones" },
  { value: "allow-all", label: "Allow All", desc: "Auto-approve all tool calls in this thread" },
];

export const QUICK_PROMPTS: Array<{
  id: string;
  label: string;
  hint: string;
  prompt: string;
  icon: "code" | "git" | "browser" | "review";
}> = [
  {
    id: "codebase",
    label: "Map this codebase",
    hint: "Architecture, entry points, and structure",
    prompt:
      "Inspect the project structure in this working directory and summarize the architecture and key entry points.",
    icon: "code",
  },
  {
    id: "git-status",
    label: "Summarize recent commits",
    hint: "Git status, diff, and what changed lately",
    prompt:
      "Run git status and recent commits in this working directory and summarize the current state.",
    icon: "git",
  },
  {
    id: "review",
    label: "Review uncommitted changes",
    hint: "Flag bugs, edge cases, and follow-ups",
    prompt:
      "Review recent git commits and uncommitted diffs in this workspace and flag any issues or follow-ups.",
    icon: "review",
  },
  {
    id: "browser",
    label: "Browser workflow",
    hint: "Use Playwright to inspect or fill a portal",
    prompt:
      "Use Playwright to open the browser and help me review and complete my timesheet.",
    icon: "browser",
  },
];

export const CLEAN_COMMS_STORAGE_KEY = "jarvis.chat.cleanComms.v1";
export const CLEAN_COMMS_EVENT = "jarvis-clean-comms-change";

export function formatAgentFallbackLabel(agentId: string): string {
  if (agentId === "jarvis") return "Jarvis";
  return agentId
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
}

export function formatHarnessLabel(harness?: string | null): string {
  if (!harness) return "Copilot SDK";
  const normalized = harness.toLowerCase();
  if (normalized.includes("copilot")) return "Copilot SDK";
  return harness;
}

export function getPathBasename(fullPath?: string | null): string {
  if (!fullPath) return "Default";
  const trimmed = fullPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return fullPath.trim() || "Default";
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  if (parts.length === 0) return trimmed;
  return parts[parts.length - 1];
}

export function isTaskCompleteTool(m: MessageRecord): boolean {
  if (m.role !== "tool") return false;
  const name = (m.tool_name || "").replace(/^tool\./, "").toLowerCase();
  return name === "task_complete";
}

export function shouldPromoteLegacyTaskComplete(
  messages: MessageRecord[],
  idx: number
): boolean {
  const cur = messages[idx];
  if (!isTaskCompleteTool(cur)) return false;
  const tcText = cur.content.trim();
  if (!tcText) return false;
  // Look ahead within the same user turn for a final assistant message.
  // Only promote legacy `task_complete` tool messages when there is no assistant
  // message after it, or when the assistant message is just a short preamble
  // strictly shorter than `task_complete` by >80 chars (so greetings never duplicate).
  for (let k = idx + 1; k < messages.length; k += 1) {
    const next = messages[k];
    if (next.role === "user") break;
    if (next.role === "assistant") {
      const nextLen = next.content.trim().length;
      return tcText.length > nextLen + 80;
    }
  }
  return true;
}

export function readCleanCommsPreference(): boolean {
  try {
    const raw = window.localStorage.getItem(CLEAN_COMMS_STORAGE_KEY);
    return raw !== "false";
  } catch {
    return true;
  }
}

export function writeCleanCommsPreference(enabled: boolean): void {
  try {
    window.localStorage.setItem(CLEAN_COMMS_STORAGE_KEY, enabled ? "true" : "false");
  } catch {
    // Ignore storage failures in restricted contexts
  }
  window.dispatchEvent(new CustomEvent(CLEAN_COMMS_EVENT, { detail: enabled }));
}

export function groupMessagesForCanvas(
  messages: MessageRecord[],
  cleanComms: boolean
): StreamSegment[] {
  const segments: StreamSegment[] = [];
  let i = 0;
  while (i < messages.length) {
    const cur = messages[i];
    if (cur.role !== "tool") {
      segments.push({ kind: "message", message: cur });
      i += 1;
      continue;
    }
    if (isTaskCompleteTool(cur)) {
      if (shouldPromoteLegacyTaskComplete(messages, i)) {
        segments.push({ kind: "message", message: { ...cur, role: "assistant" } });
      }
      // Otherwise suppress redundant legacy `task_complete` meta-summary so only the real assistant reply renders.
      i += 1;
      continue;
    }
    const group: MessageRecord[] = [cur];
    let j = i + 1;
    while (
      j < messages.length &&
      messages[j].role === "tool" &&
      !isTaskCompleteTool(messages[j])
    ) {
      group.push(messages[j]);
      j += 1;
    }
    if (cleanComms) {
      // In Clean Comms Mode, compact 1 or more consecutive completed tool steps into a muted chip
      segments.push({
        kind: "tool-group",
        id: `tg-${group[0].id}`,
        tools: group,
      });
    } else {
      // Verbose / Show Steps mode expands full ToolStepCards immediately
      for (const toolMsg of group) {
        segments.push({ kind: "message", message: toolMsg });
      }
    }
    i = j;
  }
  return segments;
}

export function computeLinkedSwarmMeta(
  linkedSwarm: SwarmRecord | null,
  thread: ThreadRecord | null
): LinkedSwarmMeta | null {
  if (!linkedSwarm || !thread) return null;
  const rawStatus = linkedSwarm.status.toLowerCase();
  const status: "active" | "paused" | "completed" | "failed" =
    rawStatus === "paused"
      ? "paused"
      : rawStatus === "completed"
        ? "completed"
        : rawStatus === "failed"
          ? "failed"
          : "active";
  const matchedWorker =
    linkedSwarm.workers.find((w) => w.thread_id === thread.id) ?? null;
  const totalWorkers = linkedSwarm.workers.length;
  const workingCount = linkedSwarm.workers.filter(
    (w) => w.status.toLowerCase() === "working"
  ).length;
  const blockedCount = linkedSwarm.workers.filter(
    (w) => w.status.toLowerCase() === "blocked"
  ).length;
  const errorCount = linkedSwarm.workers.filter(
    (w) => w.status.toLowerCase() === "error"
  ).length;
  const hasActiveWorkers = workingCount > 0 || blockedCount > 0;
  const postLabel = linkedSwarm.message_count === 1 ? "post" : "posts";
  const statsLabel =
    totalWorkers === 0
      ? status === "completed"
        ? `Completed · ${linkedSwarm.message_count} ${postLabel}`
        : status === "failed"
          ? `Failed · ${linkedSwarm.message_count} ${postLabel}`
          : "Coordinator planning…"
      : `${workingCount} working · ${totalWorkers} ${
          totalWorkers === 1 ? "worker" : "workers"
        } · ${linkedSwarm.message_count} ${postLabel}`;
  const roleLabel = matchedWorker
    ? `@${matchedWorker.roster_name} · Worker in "${linkedSwarm.title}"`
    : `Swarm · ${linkedSwarm.title}`;
  return {
    swarm: linkedSwarm,
    status,
    roleLabel,
    statsLabel,
    blockedCount,
    errorCount,
    hasActiveWorkers,
  };
}
