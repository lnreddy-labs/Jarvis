import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient, type ApprovalDecisionPayload } from "../lib/client";
import { buildDynamicGreeting } from "../lib/greetings";
import {
  ACCEPT_ATTRIBUTE,
  MAX_ATTACHMENT_BYTES,
  compressImageToDataUrl,
  createPastedTextAttachment,
  createWorkspaceAttachment,
  fileToBase64,
  formatFileSize,
  generateAttachmentId,
  inferAttachmentKind,
  inferMimeType,
  isImageAttachment,
  normalizeAttachment,
  parseDataUrl,
  readTextPreviewAndLines,
  resolveAttachmentUrl,
  shouldCollapseLargePaste,
  textToBase64,
  uploadAttachment,
  type ComposerAttachment,
} from "../lib/attachments";
import { browserActions, useBrowserStore } from "../state/browserStore";
import { fetchVoiceStatus, type VoiceStatusResponse } from "../lib/voice";
import { cleanReasoningForDisplay, stripSeenThoughtSections } from "../lib/reasoning";
import type {
  A2ATaskRecord,
  AgentSummary,
  ApprovalRecord,
  AttachmentRecord,
  BusEvent,
  ClarificationRecord,
  HarnessStatusResponse,
  McpIntegration,
  MessageRecord,
  ProvidersStatusResponse,
  RunRecord,
  SubagentRunRecord,
  SwarmRecord,
  ThreadAgentMode,
  ThreadPermissionMode,
  ThreadRecord,
  ThreadUsageResponse,
  ThreadWorkspacePatch,
} from "../types/jarvis";
import { ApprovalCard } from "./ApprovalCard";
import {
  AttachmentChips,
  DragDropOverlay,
  MessageAttachments,
} from "./AttachmentChips";
import { ClarificationCard } from "./ClarificationCard";
import { LiveActivityCard } from "./LiveActivityCard";
import { MarkdownBody } from "./MarkdownBody";
import { ProviderSwitcher } from "./ProviderSwitcher";
import { SpeakButton } from "./SpeakButton";
import { DeliverableActions } from "./DeliverableActions";
import { InlineSubagentStrip } from "./SubagentMonitor";
import { ThreadUsagePill } from "./ThreadUsagePill";
import { ToolStepCard, summarizeToolOutcome } from "./ToolStepCard";
import "../surfaces/chat/LinkedWorkRail.css";
import "../surfaces/chat/CalmChat.css";
import { VoiceModeOverlay } from "./VoiceModeOverlay";
import {
  WorkspaceMentionPopover,
  extractAtMentionQuery,
  type AtMentionMatch,
  type WorkspaceMentionSelection,
} from "./WorkspaceMentionPopover";
import type { ResolvedTheme, ThemePreference } from "../lib/theme";

interface ThreadChatProps {
  thread: ThreadRecord | null;
  messages: MessageRecord[];
  threadUsage?: ThreadUsageResponse | null;
  pendingApprovals: ApprovalRecord[];
  pendingClarifications?: ClarificationRecord[];
  streamingText?: string | null;
  reasoningText?: string | null;
  sending: boolean;
  activeRun?: RunRecord | null;
  liveTasks?: A2ATaskRecord[];
  liveEvents?: BusEvent[];
  subagents?: SubagentRunRecord[];
  onInspectSubagent?: (subagentId: string) => void;
  onOpenSubagentMonitor?: () => void;
  linkedSwarm?: SwarmRecord | null;
  onOpenSwarmBoard?: (swarmId?: string) => void;
  onStopSwarm?: (swarmId: string) => Promise<void>;
  harnessStatus?: HarnessStatusResponse | null;
  integrations?: McpIntegration[];
  agents?: AgentSummary[];
  cancelling?: boolean;
  onCancelRun?: (runId: string, threadId?: string) => Promise<void>;
  onOpenThread?: (threadId: string) => void;
  onSendMessage: (
    threadId: string,
    content: string,
    dryRun?: boolean,
    attachments?: AttachmentRecord[],
    targetAgentId?: string | null
  ) => Promise<void>;
  onTriggerAgent: (agentId: string, dryRun?: boolean) => Promise<void>;
  onDecideApproval: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onAnswerClarification?: (
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) => Promise<void>;
  onNewChat?: (agentId: string) => Promise<void>;
  onUpdateThread?: (threadId: string, patch: ThreadWorkspacePatch) => Promise<void>;
  splitMode?: boolean;
  isSecondaryPane?: boolean;
  allThreads?: ThreadRecord[];
  onChangeThread?: (threadId: string) => void;
  onToggleSplit?: () => void;
  onCloseSplit?: () => void;
  sidebarOpen?: boolean;
  onToggleSidebar?: () => void;
  inspectorOpen?: boolean;
  onToggleInspector?: () => void;
  resolvedTheme?: ResolvedTheme;
  themePreference?: ThemePreference;
  onToggleTheme?: () => void;
  connected?: boolean;
  providerName?: string;
  providersStatus?: ProvidersStatusResponse | null;
  switchingProvider?: boolean;
  refreshingProviders?: boolean;
  onSelectProvider?: (provider: string, model?: string) => Promise<void>;
  onRefreshProviders?: () => Promise<void>;
  preferredName?: string | null;
  onSavePreferredName?: (name: string) => Promise<void> | void;
  voiceRevision?: number;
  onSaveToWiki?: (content: string, title: string, threadId?: string) => Promise<void> | void;
  onOpenWikiLink?: (target: string) => void;
  linkedWorkCount?: number;
  linkedWorkActiveCount?: number;
  linkedWorkPendingInputCount?: number;
  linkedWorkOpen?: boolean;
  onToggleLinkedWork?: () => void;
  onPromoteToMission?: () => void;
}

const MAX_ATTACHMENTS = 10;

const DEFAULT_HARNESS_TOOLS = [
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

function formatAgentFallbackLabel(agentId: string): string {
  if (agentId === "jarvis") return "Jarvis";
  return agentId
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
}

function formatHarnessLabel(harness?: string | null): string {
  if (!harness) return "Copilot SDK";
  const normalized = harness.toLowerCase();
  if (normalized.includes("copilot")) return "Copilot SDK";
  return harness;
}

function getPathBasename(fullPath?: string | null): string {
  if (!fullPath) return "Default";
  const trimmed = fullPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return fullPath.trim() || "Default";
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  if (parts.length === 0) return trimmed;
  return parts[parts.length - 1];
}

const AGENT_MODE_OPTIONS: Array<{
  value: ThreadAgentMode;
  label: string;
  desc: string;
}> = [
  { value: "interactive", label: "Interactive", desc: "Turn-by-turn conversation" },
  { value: "plan", label: "Plan", desc: "Propose a plan before making edits" },
  { value: "autopilot", label: "Autopilot", desc: "Continue autonomously until done" },
];

const PERMISSION_MODE_OPTIONS: Array<{
  value: ThreadPermissionMode;
  label: string;
  desc: string;
}> = [
  { value: "manual", label: "Ask", desc: "Approve shell, writes, and MCP actions" },
  { value: "assisted", label: "Assisted", desc: "Auto-approve safe reads, ask on risky ones" },
  { value: "allow-all", label: "Allow All", desc: "Auto-approve all tool calls in this thread" },
];

const QUICK_PROMPTS: Array<{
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

type StreamSegment =
  | { kind: "message"; message: MessageRecord }
  | { kind: "tool-group"; id: string; tools: MessageRecord[] };

function isTaskCompleteTool(m: MessageRecord): boolean {
  if (m.role !== "tool") return false;
  const name = (m.tool_name || "").replace(/^tool\./, "").toLowerCase();
  return name === "task_complete";
}

function shouldPromoteLegacyTaskComplete(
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

const CLEAN_COMMS_STORAGE_KEY = "jarvis.chat.cleanComms.v1";
const CLEAN_COMMS_EVENT = "jarvis-clean-comms-change";

function readCleanCommsPreference(): boolean {
  try {
    const raw = window.localStorage.getItem(CLEAN_COMMS_STORAGE_KEY);
    return raw !== "false";
  } catch {
    return true;
  }
}

function writeCleanCommsPreference(enabled: boolean): void {
  try {
    window.localStorage.setItem(CLEAN_COMMS_STORAGE_KEY, enabled ? "true" : "false");
  } catch {
    // Ignore storage failures in restricted contexts
  }
  window.dispatchEvent(new CustomEvent(CLEAN_COMMS_EVENT, { detail: enabled }));
}

function groupMessagesForCanvas(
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

interface VisualEvidenceItem {
  attachment: AttachmentRecord;
  caption: string;
}

const GlobeIcon: React.FC<{ size?: number }> = ({ size = 15 }) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.9"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <circle cx="12" cy="12" r="10" />
    <line x1="2" y1="12" x2="22" y2="12" />
    <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
  </svg>
);

const VisualEvidenceStrip: React.FC<{
  items: VisualEvidenceItem[];
  className?: string;
  onPreviewImage: (att: AttachmentRecord) => void;
  onOpenBrowser: () => void;
}> = ({ items, className, onPreviewImage, onOpenBrowser }) => {
  if (items.length === 0) return null;
  return (
    <div
      className={`calm-evidence-strip ${className ?? ""}`.trim()}
      aria-label="Browser visual evidence"
    >
      {items.map(({ attachment, caption }) => {
        const src = resolveAttachmentUrl(attachment);
        if (!src) return null;
        return (
          <div key={attachment.id || src} className="calm-evidence-card">
            <button
              type="button"
              className="calm-evidence-thumb-btn"
              title={`${caption} — click to zoom`}
              onClick={() => onPreviewImage(attachment)}
            >
              <img
                src={src}
                alt={caption}
                className="calm-evidence-img"
                loading="lazy"
              />
              <span className="calm-evidence-zoom-badge" aria-hidden="true">
                <svg
                  width="11"
                  height="11"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2.1"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <circle cx="11" cy="11" r="7" />
                  <line x1="21" y1="21" x2="16.65" y2="16.65" />
                  <line x1="11" y1="8" x2="11" y2="14" />
                  <line x1="8" y1="11" x2="14" y2="11" />
                </svg>
                <span>Inspect</span>
              </span>
            </button>
            <div className="calm-evidence-footer">
              <div className="calm-evidence-meta">
                <span className="calm-evidence-icon" aria-hidden="true">
                  <svg
                    width="12"
                    height="12"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.9"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <rect x="3" y="4" width="18" height="14" rx="2" />
                    <line x1="3" y1="9" x2="21" y2="9" />
                  </svg>
                </span>
                <span className="calm-evidence-caption" title={caption}>
                  {caption}
                </span>
              </div>
              <button
                type="button"
                className="calm-evidence-open-btn"
                title="Open Live Browser"
                aria-label="Open Live Browser"
                onClick={onOpenBrowser}
              >
                <GlobeIcon size={13} />
              </button>
            </div>
          </div>
        );
      })}
    </div>
  );
};

const BrowserHeaderTrigger: React.FC<{
  stageOpen: boolean;
  running: boolean;
  isAgentBrowsing: boolean;
  activeDomain: string | null;
  liveActionLabel: string | null;
  needsHumanControl: boolean;
  handoffReason: string | null;
  controlOwner: "agent" | "human";
}> = ({
  stageOpen,
  running,
  isAgentBrowsing,
  activeDomain,
  liveActionLabel,
  needsHumanControl,
  handoffReason,
  controlOwner,
}) => {
  // State 1 — Handoff Needed
  if (needsHumanControl) {
    return (
      <button
        type="button"
        className="calm-browser-pill is-handoff"
        title={
          handoffReason
            ? `Browser input needed: ${handoffReason}`
            : "Browser input needed — click to take control"
        }
        aria-label={
          handoffReason
            ? `Browser input needed: ${handoffReason}`
            : "Browser input needed — click to take control"
        }
        onClick={() => browserActions.openStage()}
      >
        <span className="calm-browser-dot is-amber" aria-hidden="true" />
        <span className="calm-browser-pill-text">Browser Input</span>
        <span className="calm-browser-pill-cta" aria-hidden="true">
          · Take Control
        </span>
      </button>
    );
  }

  // State 2 — Agent Actively Browsing (Ambient Background Pill)
  if (isAgentBrowsing && !stageOpen) {
    const browsingLabel = activeDomain ? `Browsing ${activeDomain}` : "Browsing";
    const tooltip = liveActionLabel
      ? `${liveActionLabel} — click to watch live`
      : activeDomain
        ? `Jarvis is browsing ${activeDomain} — click to watch live`
        : "Jarvis is browsing — click to watch live";
    return (
      <button
        type="button"
        className="calm-browser-pill is-browsing"
        title={tooltip}
        aria-label={`${browsingLabel} — Watch live browser`}
        onClick={() => browserActions.openStage()}
      >
        <span className="calm-browser-dot is-live" aria-hidden="true" />
        <span className="calm-browser-pill-label truncate">{browsingLabel}</span>
        <span className="calm-browser-pill-sep" aria-hidden="true">
          ·
        </span>
        <span className="calm-browser-pill-watch">Watch</span>
      </button>
    );
  }

  // State 3 — Idle / Stage Open
  const title = stageOpen
    ? "Close Live Browser (Ctrl+Shift+B)"
    : running
      ? "Open Live Browser — session active (Ctrl+Shift+B)"
      : "Open Live Browser (Ctrl+Shift+B)";

  return (
    <button
      type="button"
      className={`calm-browser-icon-btn ${stageOpen ? "is-open" : ""}`}
      title={title}
      aria-label={stageOpen ? "Close Live Browser" : "Open Live Browser"}
      aria-pressed={stageOpen}
      onClick={() => browserActions.toggleStage()}
    >
      <GlobeIcon size={15} />
      {!stageOpen && running && (
        <span
          className={`calm-browser-icon-dot ${
            controlOwner === "human" ? "is-amber" : "is-live"
          }`}
          aria-hidden="true"
        />
      )}
    </button>
  );
};

const ToolBatchGroup: React.FC<{
  tools: MessageRecord[];
  cleanComms: boolean;
  onPreviewImage: (att: AttachmentRecord) => void;
  onOpenBrowser: () => void;
}> = ({ tools, cleanComms, onPreviewImage, onOpenBrowser }) => {
  const [open, setOpen] = useState(false);

  const meta = useMemo(() => {
    let errCount = 0;
    let imgCount = 0;
    const names: string[] = [];
    const evidenceImages: VisualEvidenceItem[] = [];
    const seenImgs = new Set<string>();
    for (const t of tools) {
      const outcome = summarizeToolOutcome(t.content);
      if (outcome.status === "err") errCount += 1;
      if (t.attachments && t.attachments.length > 0) {
        imgCount += t.attachments.length;
        for (const att of t.attachments) {
          if (!isImageAttachment(att) || !resolveAttachmentUrl(att)) continue;
          const dedupeKey = att.id || att.url || att.data_url || "";
          if (dedupeKey && seenImgs.has(dedupeKey)) continue;
          if (dedupeKey) seenImgs.add(dedupeKey);
          evidenceImages.push({
            attachment: att,
            caption: (att.label || att.name || "").trim() || "Browser snapshot",
          });
        }
      }
      const n = (t.tool_name || "tool").replace(/^tool\./, "");
      if (!names.includes(n)) names.push(n);
    }
    return { errCount, imgCount, names, evidenceImages };
  }, [tools]);

  if (cleanComms) {
    const actionLabel =
      tools.length === 1 ? "Completed 1 action" : `Completed ${tools.length} actions`;
    return (
      <div className="mc-clean-steps-wrap">
        <button
          type="button"
          className={`mc-clean-steps-chip ${open ? "is-open" : ""} ${
            meta.errCount > 0 ? "has-err" : ""
          }`}
          aria-expanded={open}
          title={meta.names.join(", ")}
          onClick={() => setOpen((prev) => !prev)}
        >
          <span className="mc-clean-steps-icon" aria-hidden="true">
            {meta.errCount > 0 ? (
              <svg width="12" height="12" viewBox="0 0 16 16" fill="none">
                <circle cx="8" cy="8" r="6" stroke="currentColor" strokeWidth="1.5" />
                <path
                  d="M8 5.2V8.4M8 10.8H8.01"
                  stroke="currentColor"
                  strokeWidth="1.6"
                  strokeLinecap="round"
                />
              </svg>
            ) : (
              <svg width="12" height="12" viewBox="0 0 16 16" fill="none">
                <path
                  d="M3.5 8.4L6.6 11.4L12.6 4.8"
                  stroke="currentColor"
                  strokeWidth="1.7"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            )}
          </span>
          <span className="mc-clean-steps-text">
            {actionLabel}
            {meta.errCount > 0
              ? ` · ${meta.errCount} ${meta.errCount === 1 ? "issue" : "issues"}`
              : ""}
            {meta.imgCount > 0
              ? ` · ${meta.imgCount} ${meta.imgCount === 1 ? "image" : "images"}`
              : ""}
          </span>
          <span aria-hidden="true">·</span>
          <span className="mc-clean-steps-cta">{open ? "Hide steps" : "View steps"}</span>
        </button>

        {!open && meta.evidenceImages.length > 0 && (
          <VisualEvidenceStrip
            items={meta.evidenceImages}
            onPreviewImage={onPreviewImage}
            onOpenBrowser={onOpenBrowser}
          />
        )}

        {open && (
          <div className="mc-clean-steps-body">
            {tools.map((m) => (
              <ToolStepCard
                key={m.id}
                message={m}
                compact
                onPreviewImage={onPreviewImage}
              />
            ))}
          </div>
        )}
      </div>
    );
  }

  const previewNames =
    meta.names.length <= 3
      ? meta.names.join(", ")
      : `${meta.names.slice(0, 3).join(", ")} +${meta.names.length - 3}`;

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
          Used {tools.length} tool steps
        </span>
        <span className="mc-tool-batch-names truncate">{previewNames}</span>
      </button>
      {open && (
        <div className="mc-tool-batch-body">
          {tools.map((m) => (
            <ToolStepCard key={m.id} message={m} onPreviewImage={onPreviewImage} />
          ))}
        </div>
      )}
    </div>
  );
};

const CleanLiveStatusStrip: React.FC<{
  activeRun: RunRecord;
  agentTitle: string;
  tasks: A2ATaskRecord[];
  threadEvents: BusEvent[];
  onExpandTrace: () => void;
}> = ({ activeRun, agentTitle, tasks, threadEvents, onExpandTrace }) => {
  const [elapsedMs, setElapsedMs] = useState(() =>
    Math.max(0, Date.now() - Date.parse(activeRun.started_at))
  );

  useEffect(() => {
    const startMs = Date.parse(activeRun.started_at);
    const update = () => setElapsedMs(Math.max(0, Date.now() - startMs));
    update();
    const timer = window.setInterval(update, 500);
    return () => window.clearInterval(timer);
  }, [activeRun.id, activeRun.started_at]);

  const statusText = useMemo(() => {
    if (activeRun.status === "waiting_approval") {
      return `${agentTitle} · awaiting your approval`;
    }
    if (activeRun.status === "waiting_input") {
      return `${agentTitle} · awaiting your input`;
    }
    if (activeRun.status === "waiting_auth") {
      return `${agentTitle} · awaiting sign-in`;
    }

    const activeTasks = tasks.filter(
      (t) =>
        t.correlation_id === activeRun.correlation_id &&
        t.child_run_id !== activeRun.id &&
        (t.state === "submitted" || t.state === "working")
    );
    if (activeTasks.length === 1) {
      return `${agentTitle} · working with ${activeTasks[0].to_agent_name}…`;
    }
    if (activeTasks.length > 1) {
      return `${agentTitle} · running ${activeTasks.length} background tasks…`;
    }

    // Find latest currently running tool event for this run
    const runStartMs = Date.parse(activeRun.started_at);
    const ordered = threadEvents
      .filter((e) => {
        if (e.kind !== "tool_call_started" && e.kind !== "tool_call_completed") return false;
        if (e.run_id && e.run_id === activeRun.id) return true;
        return (
          !e.run_id &&
          e.thread_id === activeRun.thread_id &&
          !Number.isNaN(runStartMs) &&
          Date.parse(e.created_at) >= runStartMs - 2000
        );
      })
      .slice()
      .reverse();

    const runningStack: string[] = [];
    for (const evt of ordered) {
      const payload = (evt.payload ?? {}) as {
        tool?: string;
        tool_name?: string;
        name?: string;
      };
      const name = (payload.tool || payload.tool_name || payload.name || "action").replace(
        /^tool\./,
        ""
      );
      if (evt.kind === "tool_call_started") {
        runningStack.push(name);
      } else {
        const idx = runningStack.lastIndexOf(name);
        if (idx >= 0) runningStack.splice(idx, 1);
      }
    }
    const activeTool = runningStack[runningStack.length - 1];
    if (activeTool) {
      return `${agentTitle} · running ${activeTool}…`;
    }
    return `${agentTitle} · working…`;
  }, [activeRun, agentTitle, tasks, threadEvents]);

  const isWaiting =
    activeRun.status === "waiting_approval" ||
    activeRun.status === "waiting_input" ||
    activeRun.status === "waiting_auth";

  const totalSec = elapsedMs / 1000;
  const elapsedLabel =
    totalSec < 60
      ? `${totalSec.toFixed(0)}s`
      : `${Math.floor(totalSec / 60)}m ${String(Math.floor(totalSec % 60)).padStart(2, "0")}s`;

  return (
    <div
      className={`mc-clean-live-strip ${isWaiting ? "is-waiting" : ""}`}
      role="status"
      aria-live="polite"
    >
      <div className="mc-clean-live-left">
        <span
          className="live-pulse-dot"
          aria-hidden="true"
          style={isWaiting ? { background: "var(--warn)", animation: "none" } : undefined}
        />
        <span className="mc-clean-live-text truncate">{statusText}</span>
        <span className="mc-clean-live-meta">{elapsedLabel}</span>
      </div>
      <button
        type="button"
        className="mc-clean-live-toggle"
        onClick={onExpandTrace}
      >
        View trace
      </button>
    </div>
  );
};

const ThinkingBlock: React.FC<{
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

type ComposerPopover = null | "plus" | "usage";
type PlusMenuView = "root" | "tools" | "mode" | "permissions";

interface QueuedDraft {
  id: string;
  content: string;
  attachments: AttachmentRecord[];
  targetAgentId: string | null;
  dryRun: boolean;
  swarm: boolean;
}

export const ThreadChat: React.FC<ThreadChatProps> = ({
  thread,
  messages,
  threadUsage = null,
  pendingApprovals,
  pendingClarifications = [],
  streamingText = null,
  reasoningText = null,
  sending,
  activeRun = null,
  liveTasks = [],
  liveEvents = [],
  subagents = [],
  onInspectSubagent,
  onOpenSubagentMonitor,
  linkedSwarm = null,
  onOpenSwarmBoard,
  onStopSwarm,
  harnessStatus = null,
  integrations = [],
  agents = [],
  cancelling = false,
  onCancelRun,
  onOpenThread,
  onSendMessage,
  onTriggerAgent,
  onDecideApproval,
  onAnswerClarification,
  onUpdateThread,
  splitMode = false,
  isSecondaryPane = false,
  allThreads = [],
  onChangeThread,
  onToggleSplit,
  onCloseSplit,
  sidebarOpen = true,
  onToggleSidebar,
  inspectorOpen = false,
  onToggleInspector,
  connected = true,
  providerName = "...",
  providersStatus = null,
  switchingProvider = false,
  refreshingProviders = false,
  onSelectProvider,
  onRefreshProviders,
  preferredName = null,
  onSavePreferredName,
  voiceRevision = 0,
  onSaveToWiki,
  onOpenWikiLink,
  linkedWorkCount = 0,
  linkedWorkActiveCount = 0,
  linkedWorkPendingInputCount = 0,
  linkedWorkOpen = false,
  onToggleLinkedWork,
  onPromoteToMission,
}) => {
  const [draft, setDraft] = useState("");
  const [cleanComms, setCleanComms] = useState<boolean>(() => readCleanCommsPreference());
  const [liveTraceExpanded, setLiveTraceExpanded] = useState(false);
  const [dryRunMode, setDryRunMode] = useState(false);
  const [pendingAttachments, setPendingAttachments] = useState<ComposerAttachment[]>([]);
  const [attachmentError, setAttachmentError] = useState<string | null>(null);
  const [isDragging, setIsDragging] = useState(false);
  const [lightboxImage, setLightboxImage] = useState<AttachmentRecord | null>(null);
  const [stopArmed, setStopArmed] = useState(false);
  const [mentionMatch, setMentionMatch] = useState<AtMentionMatch | null>(null);
  const [selectedTargetAgent, setSelectedTargetAgent] = useState<AgentSummary | null>(null);
  const [swarmMode, setSwarmMode] = useState(false);
  const [stoppingLinkedSwarm, setStoppingLinkedSwarm] = useState(false);
  const [voiceStatus, setVoiceStatus] = useState<VoiceStatusResponse | null>(null);
  const [voiceModeActive, setVoiceModeActive] = useState(false);

  // Inline title & directory edit states
  const [editingTitle, setEditingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState("");
  const [editingDir, setEditingDir] = useState(false);
  const [dirDraft, setDirDraft] = useState("");
  const [savingWorkspace, setSavingWorkspace] = useState(false);

  // Dynamic home greeting clock + inline preferred name editor
  const [greetingNow, setGreetingNow] = useState<number>(() => Date.now());
  const [editingPreferredName, setEditingPreferredName] = useState(false);
  const [preferredNameDraft, setPreferredNameDraft] = useState("");
  const preferredNameInputRef = useRef<HTMLInputElement>(null);

  // Composer inline popovers & header overflow menu
  const [openPopover, setOpenPopover] = useState<ComposerPopover>(null);
  const [plusView, setPlusView] = useState<PlusMenuView>("root");
  const [headerMenuOpen, setHeaderMenuOpen] = useState(false);
  const [copiedMsgId, setCopiedMsgId] = useState<string | null>(null);
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const [queuedByThread, setQueuedByThread] = useState<Record<string, QueuedDraft[]>>({});
  const drainingQueueIdRef = useRef<string | null>(null);

  // Reactive Live Browser state for contextual header trigger, `+` menu & Snap-to-Chat intake
  const browserStageOpen = useBrowserStore((s) => s.stageOpen);
  const browserRunning = useBrowserStore((s) => Boolean(s.status?.running));
  const browserIsAgentBrowsing = useBrowserStore((s) => s.isAgentBrowsing);
  const browserActiveDomain = useBrowserStore((s) => s.activeDomain);
  const browserLiveActionLabel = useBrowserStore((s) => s.liveActionLabel);
  const browserNeedsHumanControl = useBrowserStore((s) => s.needsHumanControl);
  const browserHandoffReason = useBrowserStore((s) => s.handoffReason);
  const browserControlOwner = useBrowserStore((s) => s.controlOwner);
  const pendingChatScreenshot = useBrowserStore((s) => s.pendingChatScreenshot);

  const pendingAttachmentsRef = useRef<ComposerAttachment[]>([]);
  pendingAttachmentsRef.current = pendingAttachments;

  const scrollContainerRef = useRef<HTMLDivElement>(null);
  const isNearBottomRef = useRef(true);
  const bottomRef = useRef<HTMLDivElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const titleInputRef = useRef<HTMLInputElement>(null);
  const dirInputRef = useRef<HTMLInputElement>(null);
  const composerControlsRef = useRef<HTMLDivElement>(null);
  const headerMenuRef = useRef<HTMLDivElement>(null);
  const dragDepthRef = useRef(0);
  const isBusy = sending || Boolean(activeRun);
  const currentQueue = useMemo(
    () => (thread ? queuedByThread[thread.id] ?? [] : []),
    [queuedByThread, thread]
  );
  const hasUploadingAttachments = useMemo(
    () => pendingAttachments.some((att) => att.uploading),
    [pendingAttachments]
  );

  const agentById = useMemo(() => {
    const map = new Map<string, AgentSummary>();
    for (const agent of agents) {
      map.set(agent.id, agent);
    }
    return map;
  }, [agents]);

  // Fetch backend voice STT/TTS capability status on mount and whenever voice settings/secrets change
  useEffect(() => {
    const controller = new AbortController();
    fetchVoiceStatus({ signal: controller.signal })
      .then((res) => setVoiceStatus(res))
      .catch(() => {
        // Voice components fall back cleanly to browser speech recognition
      });
    return () => controller.abort();
  }, [voiceRevision]);

  // Auto-size textarea smoothly up to max-height
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
  }, [draft]);

  // Brief tap-guard prevents a fast double-tap on Send from immediately canceling the run
  useEffect(() => {
    if (!activeRun?.id && !sending) {
      setStopArmed(false);
      return;
    }
    setStopArmed(false);
    const timer = window.setTimeout(() => setStopArmed(true), 200);
    return () => window.clearTimeout(timer);
  }, [activeRun?.id, sending]);

  const toggleCleanComms = useCallback(() => {
    setCleanComms((prev) => {
      const next = !prev;
      writeCleanCommsPreference(next);
      return next;
    });
  }, []);

  useEffect(() => {
    const onSync = (e: Event) => {
      const custom = e as CustomEvent<boolean>;
      if (typeof custom.detail === "boolean") {
        setCleanComms(custom.detail);
      }
    };
    window.addEventListener(CLEAN_COMMS_EVENT, onSync);
    return () => window.removeEventListener(CLEAN_COMMS_EVENT, onSync);
  }, []);

  useEffect(() => {
    setLiveTraceExpanded(false);
  }, [activeRun?.id, thread?.id]);

  // Reset transient UI state on thread switch
  useEffect(() => {
    setEditingDir(false);
    setEditingTitle(false);
    setOpenPopover(null);
    setPlusView("root");
    setHeaderMenuOpen(false);
    setMentionMatch(null);
    setSelectedTargetAgent(null);
    setSwarmMode(false);
    setPendingAttachments([]);
    setAttachmentError(null);
    dragDepthRef.current = 0;
    setIsDragging(false);
    isNearBottomRef.current = true;
    setShowJumpBottom(false);
  }, [thread?.id]);

  useEffect(() => {
    if (editingDir) {
      dirInputRef.current?.focus();
      dirInputRef.current?.select();
    }
  }, [editingDir]);

  useEffect(() => {
    if (editingTitle) {
      titleInputRef.current?.focus();
      titleInputRef.current?.select();
    }
  }, [editingTitle]);

  // Close composer popovers on outside click or Escape
  useEffect(() => {
    if (!openPopover) return;
    const onPointerDown = (e: MouseEvent) => {
      if (
        composerControlsRef.current &&
        !composerControlsRef.current.contains(e.target as Node)
      ) {
        setOpenPopover(null);
        setPlusView("root");
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (openPopover === "plus" && plusView !== "root") {
          setPlusView("root");
        } else {
          setOpenPopover(null);
          setPlusView("root");
        }
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [openPopover, plusView]);

  // Close header overflow menu on outside click or Escape
  useEffect(() => {
    if (!headerMenuOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (
        headerMenuRef.current &&
        !headerMenuRef.current.contains(e.target as Node)
      ) {
        setHeaderMenuOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setHeaderMenuOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [headerMenuOpen]);

  // Smart auto-scroll: only pull down if user hasn't scrolled up to read earlier output
  const handleScroll = () => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    const nearBottom = distFromBottom < 96;
    isNearBottomRef.current = nearBottom;
    setShowJumpBottom(!nearBottom && el.scrollHeight > el.clientHeight + 140);
  };

  useEffect(() => {
    if (!isNearBottomRef.current) return;
    bottomRef.current?.scrollIntoView({ behavior: streamingText ? "auto" : "smooth" });
  }, [
    messages.length,
    pendingApprovals.length,
    pendingClarifications.length,
    activeRun?.id,
    liveTasks.length,
    streamingText,
  ]);

  const scrollToLatest = () => {
    isNearBottomRef.current = true;
    setShowJumpBottom(false);
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  };

  useEffect(() => {
    if (!lightboxImage) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setLightboxImage(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [lightboxImage]);

  // Seamless `Snap to Chat` screenshot intake from Live Browser
  useEffect(() => {
    if (isSecondaryPane || !pendingChatScreenshot || !thread) return;
    const { attachment, prompt } = pendingChatScreenshot;
    browserActions.consumePendingChatScreenshot();

    if (pendingAttachmentsRef.current.length >= MAX_ATTACHMENTS) {
      setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} items per message.`);
      return;
    }

    const normalized = normalizeAttachment({
      ...attachment,
      kind: "image",
      source: attachment.source || "browser_snap",
      name: attachment.name || attachment.label || "browser-snapshot.png",
      mime_type: attachment.mime_type || "image/png",
    });

    setAttachmentError(null);
    const tempId = normalized.id || generateAttachmentId();
    const targetThreadId = thread.id;
    const hasPersistedUrl = Boolean(normalized.url);
    const parsedData = normalized.data_url ? parseDataUrl(normalized.data_url) : null;

    if (prompt && prompt.trim().length > 0) {
      setDraft((prev) => (prev.trim().length === 0 ? prompt.trim() : prev));
    }

    if (hasPersistedUrl || !parsedData) {
      setPendingAttachments((prev) => {
        if (prev.length >= MAX_ATTACHMENTS) return prev;
        return [...prev, { ...normalized, id: tempId, uploading: false }];
      });
    } else {
      setPendingAttachments((prev) => {
        if (prev.length >= MAX_ATTACHMENTS) return prev;
        return [...prev, { ...normalized, id: tempId, uploading: true }];
      });

      void uploadAttachment(targetThreadId, {
        name: normalized.name,
        mime_type: parsedData.mimeType || normalized.mime_type || "image/png",
        data_base64: parsedData.base64,
        kind: "image",
        source: normalized.source || "browser_snap",
      })
        .then((uploaded) => {
          setPendingAttachments((prev) =>
            prev.map((item) =>
              item.id === tempId
                ? {
                    ...uploaded,
                    data_url: uploaded.url
                      ? undefined
                      : uploaded.data_url || normalized.data_url,
                    uploading: false,
                  }
                : item
            )
          );
        })
        .catch(() => {
          // Fall back cleanly to inline data_url so Snap to Chat still works
          setPendingAttachments((prev) =>
            prev.map((item) =>
              item.id === tempId
                ? { ...item, uploading: false, error: undefined }
                : item
            )
          );
        });
    }

    window.requestAnimationFrame(() => {
      textareaRef.current?.focus();
    });
  }, [isSecondaryPane, pendingChatScreenshot, thread]);

  const addFiles = async (files: FileList | File[]) => {
    if (!thread) return;
    setAttachmentError(null);
    const list = Array.from(files);
    if (list.length === 0) return;

    const remainingSlots = Math.max(0, MAX_ATTACHMENTS - pendingAttachments.length);
    if (remainingSlots === 0) {
      setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} items per message.`);
      return;
    }

    const selected = list.slice(0, remainingSlots);
    if (list.length > remainingSlots) {
      setAttachmentError(`Only the first ${remainingSlots} attachment(s) were added (max ${MAX_ATTACHMENTS}).`);
    }

    const validFiles: File[] = [];
    for (const file of selected) {
      if (file.size > MAX_ATTACHMENT_BYTES) {
        setAttachmentError(
          `"${file.name}" exceeds the ${formatFileSize(MAX_ATTACHMENT_BYTES)} limit.`
        );
        continue;
      }
      validFiles.push(file);
    }
    if (validFiles.length === 0) return;

    const targetThreadId = thread.id;

    await Promise.all(
      validFiles.map(async (file) => {
        const tempId = generateAttachmentId();
        const kind = inferAttachmentKind(file);
        const mime = inferMimeType(file);
        const fileName =
          file.name || (kind === "image" ? "pasted-screenshot.png" : "attachment");

        const placeholder: ComposerAttachment = {
          id: tempId,
          kind,
          name: fileName,
          mime_type: mime,
          size_bytes: file.size,
          source: "user_upload",
          uploading: true,
        };
        setPendingAttachments((prev) => [...prev, placeholder]);

        try {
          if (kind === "image") {
            const compressedDataUrl = await compressImageToDataUrl(file);
            // Show local thumbnail immediately while upload completes
            setPendingAttachments((prev) =>
              prev.map((item) =>
                item.id === tempId ? { ...item, data_url: compressedDataUrl } : item
              )
            );
            const parsed = parseDataUrl(compressedDataUrl);
            const uploadMime = parsed?.mimeType || mime;
            const dataBase64 = parsed?.base64 ?? (await fileToBase64(file));
            const uploaded = await uploadAttachment(targetThreadId, {
              name: fileName,
              mime_type: uploadMime,
              data_base64: dataBase64,
              kind: "image",
              source: "user_upload",
            });
            setPendingAttachments((prev) =>
              prev.map((item) =>
                item.id === tempId
                  ? {
                      ...uploaded,
                      data_url: uploaded.url ? undefined : uploaded.data_url || compressedDataUrl,
                      uploading: false,
                    }
                  : item
              )
            );
          } else {
            const [stats, dataBase64] = await Promise.all([
              readTextPreviewAndLines(file),
              fileToBase64(file),
            ]);
            const uploaded = await uploadAttachment(targetThreadId, {
              name: fileName,
              mime_type: mime,
              data_base64: dataBase64,
              kind: "file",
              source: "user_upload",
              preview_text: stats?.preview_text,
              line_count: stats?.line_count,
            });
            setPendingAttachments((prev) =>
              prev.map((item) =>
                item.id === tempId ? { ...uploaded, uploading: false } : item
              )
            );
          }
        } catch (err) {
          const message =
            err instanceof Error ? err.message : `Failed to attach ${fileName}`;
          setPendingAttachments((prev) =>
            prev.map((item) =>
              item.id === tempId
                ? { ...item, uploading: false, error: message }
                : item
            )
          );
          setAttachmentError(message);
        }
      })
    );
  };

  const handleFileChange = async (e: React.ChangeEvent<HTMLInputElement>) => {
    if (e.target.files && e.target.files.length > 0) {
      await addFiles(e.target.files);
      e.target.value = "";
    }
  };

  const handlePaste = async (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = Array.from(e.clipboardData?.items ?? []);
    const files: File[] = [];
    for (const item of items) {
      if (item.kind === "file") {
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
    if (files.length > 0) {
      e.preventDefault();
      await addFiles(files);
      return;
    }

    const pastedText = e.clipboardData?.getData("text/plain") ?? "";
    if (thread && shouldCollapseLargePaste(pastedText)) {
      if (pendingAttachments.length >= MAX_ATTACHMENTS) {
        setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} items per message.`);
        return;
      }
      e.preventDefault();
      setAttachmentError(null);

      const pastedChip = createPastedTextAttachment(pastedText);
      const tempId = pastedChip.id;
      const targetThreadId = thread.id;

      setPendingAttachments((prev) => [...prev, { ...pastedChip, uploading: true }]);

      try {
        const uploaded = await uploadAttachment(targetThreadId, {
          name: pastedChip.name,
          mime_type: pastedChip.mime_type,
          data_base64: textToBase64(pastedText),
          kind: "pasted_text",
          source: "paste",
          preview_text: pastedChip.preview_text,
          line_count: pastedChip.line_count,
        });
        setPendingAttachments((prev) =>
          prev.map((item) =>
            item.id === tempId ? { ...uploaded, uploading: false } : item
          )
        );
      } catch (err) {
        const message =
          err instanceof Error ? err.message : "Failed to save pasted text";
        setPendingAttachments((prev) =>
          prev.map((item) =>
            item.id === tempId ? { ...item, uploading: false, error: message } : item
          )
        );
        setAttachmentError(message);
      }
    }
  };

  const handleDragEnter = (e: React.DragEvent<HTMLDivElement>) => {
    if (Array.from(e.dataTransfer.types).includes("Files")) {
      e.preventDefault();
      dragDepthRef.current += 1;
      setIsDragging(true);
    }
  };

  const handleDragOver = (e: React.DragEvent<HTMLDivElement>) => {
    if (Array.from(e.dataTransfer.types).includes("Files")) {
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
      if (!isDragging) setIsDragging(true);
    }
  };

  const handleDragLeave = (e: React.DragEvent<HTMLDivElement>) => {
    if (Array.from(e.dataTransfer.types).includes("Files")) {
      e.preventDefault();
      dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
      if (dragDepthRef.current === 0) {
        setIsDragging(false);
      }
    }
  };

  const handleDrop = async (e: React.DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    dragDepthRef.current = 0;
    setIsDragging(false);
    if (e.dataTransfer.files && e.dataTransfer.files.length > 0) {
      await addFiles(e.dataTransfer.files);
    }
  };

  const removePendingAttachment = (id: string) => {
    setPendingAttachments((prev) => prev.filter((att) => att.id !== id));
  };

  const syncMentionState = useCallback((value: string, cursorPos: number | null) => {
    const pos = cursorPos ?? value.length;
    setMentionMatch(extractAtMentionQuery(value, pos));
  }, []);

  const handleSelectWorkspaceMention = useCallback(
    (selection: WorkspaceMentionSelection) => {
      if (mentionMatch) {
        const before = draft.slice(0, mentionMatch.start);
        const after = draft.slice(mentionMatch.end);
        const nextDraft =
          before.endsWith(" ") && after.startsWith(" ")
            ? `${before}${after.slice(1)}`
            : `${before}${after}`;
        setDraft(nextDraft);
        window.requestAnimationFrame(() => {
          const el = textareaRef.current;
          if (el) {
            el.focus();
            const nextPos = Math.min(before.length, nextDraft.length);
            el.setSelectionRange(nextPos, nextPos);
          }
        });
      }
      setMentionMatch(null);

      if (selection.kind === "agent") {
        const resolved =
          agentById.get(selection.agentId) ?? {
            id: selection.agentId,
            name: selection.name,
            version: "",
            description: selection.description ?? "",
            enabled: true,
            provider: "",
            triggers: [],
            tools: [],
            mcp_servers: [],
          };
        setSelectedTargetAgent(resolved);
        setSwarmMode(false);
        return;
      }

      setAttachmentError(null);
      setPendingAttachments((prev) => {
        if (prev.some((a) => a.path && a.path === selection.path)) {
          return prev;
        }
        if (prev.length >= MAX_ATTACHMENTS) {
          setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} items per message.`);
          return prev;
        }
        return [...prev, createWorkspaceAttachment(selection)];
      });
    },
    [draft, mentionMatch, agentById]
  );

  const handleDictationTranscript = useCallback((spokenText: string) => {
    const cleaned = spokenText.trim();
    if (!cleaned) return;
    setDraft((prev) => {
      const existing = prev.trimEnd();
      return existing ? `${existing} ${cleaned}` : cleaned;
    });
    textareaRef.current?.focus();
  }, []);

  const handleVoiceSendMessage = useCallback(
    async (spokenText: string) => {
      if (!thread || isBusy) return;
      const text = spokenText.trim();
      if (!text) return;
      isNearBottomRef.current = true;
      const wasSwarmMode = swarmMode;
      const targetId = wasSwarmMode ? null : selectedTargetAgent?.id ?? undefined;
      setSelectedTargetAgent(null);
      setSwarmMode(false);
      const finalText =
        wasSwarmMode && !/^\/swarm(?:\s|$)/i.test(text) ? `/swarm ${text}` : text;
      await onSendMessage(thread.id, finalText, dryRunMode, undefined, targetId);
    },
    [thread, isBusy, dryRunMode, onSendMessage, selectedTargetAgent, swarmMode]
  );

  const handleVoiceApprovalDecision = useCallback(
    async (approvalId: string, approved: boolean) => {
      await onDecideApproval(approvalId, {
        approved,
        note: approved ? "Approved via Voice Mode" : "Rejected via Voice Mode",
      });
    },
    [onDecideApproval]
  );

  const handleCopyMessage = async (msgId: string, content: string) => {
    try {
      await navigator.clipboard.writeText(content);
      setCopiedMsgId(msgId);
      window.setTimeout(() => {
        setCopiedMsgId((cur) => (cur === msgId ? null : cur));
      }, 1500);
    } catch {
      // ignore clipboard errors
    }
  };

  const submitCurrentDraft = async () => {
    if (!thread || hasUploadingAttachments) return;
    const text = draft.trim();
    const readyAttachments = pendingAttachments.filter((att) => !att.error);
    if (!text && readyAttachments.length === 0) return;

    const wasSwarmMode = swarmMode;
    let resolvedTargetAgentId: string | null = wasSwarmMode
      ? null
      : selectedTargetAgent?.id ?? null;
    let outgoingText = text;
    if (!wasSwarmMode && !resolvedTargetAgentId && text.startsWith("@") && agents.length > 0) {
      const manualMatch = text.match(/^@([a-zA-Z0-9._-]+)(?:\s+([\s\S]*))?$/);
      if (manualMatch) {
        const typedId = manualMatch[1].toLowerCase();
        const matchedAgent = agents.find(
          (a) => a.enabled && a.id.toLowerCase() === typedId
        );
        if (matchedAgent) {
          resolvedTargetAgentId = matchedAgent.id;
          const remainder = (manualMatch[2] ?? "").trim();
          if (remainder) {
            outgoingText = remainder;
          }
        }
      }
    }

    const outgoing: AttachmentRecord[] = readyAttachments.map(
      ({ uploading: _u, error: _e, ...rest }) => rest
    );
    setDraft("");
    setMentionMatch(null);
    setSelectedTargetAgent(null);
    setSwarmMode(false);
    setPendingAttachments([]);
    setAttachmentError(null);

    const fallbackPrompt =
      outgoing.length > 0 && outgoing.every((a) => a.kind === "image")
        ? outgoing.length === 1
          ? "Please inspect this image."
          : "Please inspect these images."
        : "Please inspect the attached files.";

    let finalContent = outgoingText || fallbackPrompt;
    if (wasSwarmMode && !/^\/swarm(?:\s|$)/i.test(finalContent.trim())) {
      finalContent = `/swarm ${finalContent.trim()}`;
    }

    if (isBusy) {
      const tid = thread.id;
      const queuedItem: QueuedDraft = {
        id: `q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        content: finalContent,
        attachments: outgoing,
        targetAgentId: wasSwarmMode ? null : resolvedTargetAgentId,
        dryRun: dryRunMode,
        swarm: wasSwarmMode,
      };
      setQueuedByThread((prev) => ({
        ...prev,
        [tid]: [...(prev[tid] ?? []), queuedItem],
      }));
      window.requestAnimationFrame(() => textareaRef.current?.focus());
      return;
    }

    scrollToLatest();
    await onSendMessage(
      thread.id,
      finalContent,
      dryRunMode,
      outgoing.length > 0 ? outgoing : undefined,
      wasSwarmMode ? null : resolvedTargetAgentId
    );
  };

  const handleEditQueuedDraft = (itemId: string) => {
    if (!thread) return;
    const tid = thread.id;
    const list = queuedByThread[tid] ?? [];
    const target = list.find((item) => item.id === itemId);
    if (!target) return;
    setQueuedByThread((prev) => ({
      ...prev,
      [tid]: (prev[tid] ?? []).filter((item) => item.id !== itemId),
    }));
    setDraft((prev) => (prev.trim() ? `${target.content}\n${prev}` : target.content));
    if (target.targetAgentId) {
      const matched = agentById.get(target.targetAgentId) ?? null;
      setSelectedTargetAgent(matched);
    }
    if (target.swarm) {
      setSwarmMode(true);
    }
    window.requestAnimationFrame(() => textareaRef.current?.focus());
  };

  const handleRemoveQueuedDraft = (itemId: string) => {
    if (!thread) return;
    const tid = thread.id;
    setQueuedByThread((prev) => ({
      ...prev,
      [tid]: (prev[tid] ?? []).filter((item) => item.id !== itemId),
    }));
  };

  // Auto-dispatch the next queued follow-up as soon as the active run finishes
  useEffect(() => {
    if (!thread || isBusy || activeRun || sending) return;
    const nextItem = currentQueue[0];
    if (!nextItem) return;
    if (drainingQueueIdRef.current === nextItem.id) return;

    drainingQueueIdRef.current = nextItem.id;
    const tid = thread.id;
    setQueuedByThread((prev) => {
      const remaining = (prev[tid] ?? []).filter((item) => item.id !== nextItem.id);
      if (remaining.length === 0) {
        const nextMap = { ...prev };
        delete nextMap[tid];
        return nextMap;
      }
      return { ...prev, [tid]: remaining };
    });

    isNearBottomRef.current = true;
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
    void Promise.resolve(
      onSendMessage(
        tid,
        nextItem.content,
        nextItem.dryRun,
        nextItem.attachments.length > 0 ? nextItem.attachments : undefined,
        nextItem.swarm ? null : nextItem.targetAgentId
      )
    ).finally(() => {
      if (drainingQueueIdRef.current === nextItem.id) {
        drainingQueueIdRef.current = null;
      }
    });
  }, [thread, isBusy, activeRun, sending, currentQueue, onSendMessage]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    await submitCurrentDraft();
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (mentionMatch && ["ArrowUp", "ArrowDown", "Enter", "Tab", "Escape"].includes(e.key)) {
      return;
    }
    if (e.key === "Backspace" && !draft) {
      if (selectedTargetAgent) {
        e.preventDefault();
        setSelectedTargetAgent(null);
        return;
      }
      if (swarmMode) {
        e.preventDefault();
        setSwarmMode(false);
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void submitCurrentDraft();
    }
  };

  const effectiveWorkingDir =
    thread?.working_directory || harnessStatus?.default_working_directory || "";
  const workingDirBasename = getPathBasename(effectiveWorkingDir);
  const rawPerm = thread?.permission_mode;
  const permissionMode: ThreadPermissionMode =
    rawPerm === "allow-all" || rawPerm === "autopilot"
      ? "allow-all"
      : rawPerm === "assisted"
        ? "assisted"
        : "manual";
  const agentMode: ThreadAgentMode = thread?.agent_mode ?? "interactive";
  const enabledMcpSet = new Set(thread?.enabled_mcp_servers ?? []);
  const enabledMcpCount = integrations.filter((s) => enabledMcpSet.has(s.id)).length;
  const harnessLabel = formatHarnessLabel(thread?.harness ?? harnessStatus?.active_harness);
  const harnessToolsCount =
    harnessStatus?.builtin_tools && harnessStatus.builtin_tools.length > 0
      ? harnessStatus.builtin_tools.length
      : DEFAULT_HARNESS_TOOLS.length;

  const currentModeMeta =
    AGENT_MODE_OPTIONS.find((o) => o.value === agentMode) ?? AGENT_MODE_OPTIONS[0];
  const currentPermMeta =
    PERMISSION_MODE_OPTIONS.find((o) => o.value === permissionMode) ?? PERMISSION_MODE_OPTIONS[0];

  const isAutomationThread = Boolean(thread && thread.agent_id !== "jarvis");
  const threadAgent = thread ? agentById.get(thread.agent_id) : undefined;
  const assistantDisplayName = isAutomationThread
    ? threadAgent?.name || thread?.agent_id || "Agent"
    : "Jarvis";
  const streamingAgentId = activeRun?.agent_id?.trim() || null;
  const streamingAgent = streamingAgentId ? agentById.get(streamingAgentId) : undefined;
  const streamingDisplayName = streamingAgentId
    ? streamingAgentId === "jarvis"
      ? "Jarvis"
      : streamingAgent?.name || formatAgentFallbackLabel(streamingAgentId)
    : assistantDisplayName;

  const startEditingTitle = () => {
    if (!onUpdateThread || !thread) return;
    setTitleDraft(thread.title);
    setEditingTitle(true);
  };

  const commitTitle = async () => {
    setEditingTitle(false);
    if (!onUpdateThread || !thread) return;
    const next = titleDraft.trim();
    if (!next || next === thread.title) return;
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { title: next });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const [pickingDir, setPickingDir] = useState(false);

  const startEditingDir = () => {
    if (!onUpdateThread || !thread) return;
    setDirDraft(effectiveWorkingDir);
    setEditingDir(true);
  };

  const handleBrowseWorkingDir = async () => {
    if (!onUpdateThread || !thread || pickingDir) return;
    setPickingDir(true);
    try {
      const res = await jarvisClient.pickWorkspaceFolder(
        dirDraft.trim() || effectiveWorkingDir || null,
        "Select Working Directory"
      );
      if (!res.canceled && res.path) {
        setDirDraft(res.path);
        setEditingDir(false);
        setSavingWorkspace(true);
        try {
          await onUpdateThread(thread.id, { working_directory: res.path });
        } finally {
          setSavingWorkspace(false);
        }
      }
    } catch {
      // Fall back to inline text input if OS dialog is unavailable
      setDirDraft(effectiveWorkingDir);
      setEditingDir(true);
    } finally {
      setPickingDir(false);
    }
  };

  const commitWorkingDir = async () => {
    setEditingDir(false);
    if (!onUpdateThread || !thread) return;
    const nextDir = dirDraft.trim();
    const currentDir = (thread.working_directory ?? "").trim();
    if (!nextDir || nextDir === currentDir) return;
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { working_directory: nextDir });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const handlePermissionChange = async (mode: ThreadPermissionMode) => {
    setOpenPopover(null);
    setPlusView("root");
    if (!onUpdateThread || !thread || permissionMode === mode) return;
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { permission_mode: mode });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const handleAgentModeChange = async (mode: ThreadAgentMode) => {
    setOpenPopover(null);
    setPlusView("root");
    if (!onUpdateThread || !thread || agentMode === mode) return;
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { agent_mode: mode });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const handleToggleMcpServer = async (serverId: string) => {
    if (!onUpdateThread || !thread) return;
    const current = thread.enabled_mcp_servers ?? [];
    const next = current.includes(serverId)
      ? current.filter((id) => id !== serverId)
      : [...current, serverId];
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { enabled_mcp_servers: next });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const streamSegments = useMemo(
    () => groupMessagesForCanvas(messages, cleanComms),
    [messages, cleanComms]
  );

  const latestAssistantMessage = useMemo(() => {
    for (let i = messages.length - 1; i >= 0; i -= 1) {
      const m = messages[i];
      if (m.role === "assistant" && m.content.trim().length > 0) {
        return { id: m.id, content: m.content };
      }
    }
    return null;
  }, [messages]);

  const isEmptyThread =
    messages.length === 0 &&
    pendingApprovals.length === 0 &&
    pendingClarifications.length === 0 &&
    !streamingText &&
    !activeRun;

  useEffect(() => {
    if (!isEmptyThread) return;
    setGreetingNow(Date.now());
    const id = window.setInterval(() => setGreetingNow(Date.now()), 60_000);
    return () => window.clearInterval(id);
  }, [isEmptyThread, thread?.id]);

  useEffect(() => {
    if (editingPreferredName) {
      preferredNameInputRef.current?.focus();
      preferredNameInputRef.current?.select();
    }
  }, [editingPreferredName]);

  const dynamicGreeting = useMemo(
    () =>
      buildDynamicGreeting({
        preferredName,
        now: new Date(greetingNow),
        seedKey: thread?.id ?? "home",
      }),
    [preferredName, greetingNow, thread?.id]
  );

  const openPreferredNameEditor = () => {
    setPreferredNameDraft(preferredName ?? "");
    setEditingPreferredName(true);
  };

  const commitPreferredName = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const next = preferredNameDraft.trim();
    setEditingPreferredName(false);
    if (onSavePreferredName) {
      await onSavePreferredName(next);
    }
  };

  const linkedSwarmMeta = useMemo(() => {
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
  }, [linkedSwarm, thread]);

  const displayThreadTitle =
    thread &&
    (thread.is_main_stream || thread.title === "Jarvis · Main Stream") &&
    (!thread.title ||
      thread.title === "Jarvis · Main Stream" ||
      thread.title === "Main Stream")
      ? "Jarvis"
      : thread?.title ?? "New thread";

  const normalizedDefaultDir = (harnessStatus?.default_working_directory ?? "")
    .trim()
    .replace(/[\\/]+$/, "")
    .toLowerCase();
  const normalizedThreadDir = (thread?.working_directory ?? "")
    .trim()
    .replace(/[\\/]+$/, "")
    .toLowerCase();
  const isCustomFolder = Boolean(
    normalizedThreadDir &&
      (normalizedDefaultDir
        ? normalizedThreadDir !== normalizedDefaultDir
        : workingDirBasename.toLowerCase() !== "jarvis" &&
          workingDirBasename.toLowerCase() !== "default")
  );

  const hasComposerCustomizations =
    pendingAttachments.length > 0 ||
    agentMode !== "interactive" ||
    permissionMode !== "manual" ||
    enabledMcpCount > 0 ||
    dryRunMode ||
    swarmMode;
  const hasWarnComposerCustomizations =
    agentMode === "autopilot" || permissionMode === "allow-all" || dryRunMode;

  const showWorkHeaderButton =
    !isSecondaryPane &&
    Boolean(onToggleLinkedWork) &&
    (linkedWorkCount > 0 || linkedWorkPendingInputCount > 0);

  if (!thread) {
    return (
      <div className="chat-pane-inner">
        <header className="mc-header calm-chat-header">
          <div className="mc-header-left">
            {!isSecondaryPane && !sidebarOpen && onToggleSidebar && (
              <button
                type="button"
                className="header-icon-btn"
                title="Show sidebar (Cmd/Ctrl + B)"
                aria-label="Show sidebar"
                onClick={onToggleSidebar}
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                  <rect x="3" y="3" width="18" height="18" rx="2" />
                  <line x1="9" y1="3" x2="9" y2="21" />
                </svg>
              </button>
            )}
            <span className="mc-title">Jarvis</span>
          </div>
          <div className="mc-header-right">
            {!isSecondaryPane && (
              <BrowserHeaderTrigger
                stageOpen={browserStageOpen}
                running={browserRunning}
                isAgentBrowsing={browserIsAgentBrowsing}
                activeDomain={browserActiveDomain}
                liveActionLabel={browserLiveActionLabel}
                needsHumanControl={browserNeedsHumanControl}
                handoffReason={browserHandoffReason}
                controlOwner={browserControlOwner}
              />
            )}
          </div>
        </header>
        <div className="empty-center">
          <p>Select a thread or start a new one from the sidebar.</p>
        </div>
      </div>
    );
  }

  return (
    <div
      className={`chat-pane-inner ${isSecondaryPane ? "secondary-pane" : ""} ${
        isDragging ? "chat-drop-active" : ""
      }`}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      {/* Ultra-Clean 46px Top Header */}
      <header className="mc-header calm-chat-header">
        <div className="mc-header-left">
          {!isSecondaryPane && !sidebarOpen && onToggleSidebar && (
            <button
              type="button"
              className="header-icon-btn"
              title="Show sidebar (Cmd/Ctrl + B)"
              aria-label="Show sidebar"
              onClick={onToggleSidebar}
            >
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                <rect x="3" y="3" width="18" height="18" rx="2" />
                <line x1="9" y1="3" x2="9" y2="21" />
              </svg>
            </button>
          )}

          {isSecondaryPane && allThreads.length > 0 && onChangeThread ? (
            <select
              className="thread-title-select"
              value={thread.id}
              onChange={(e) => onChangeThread(e.target.value)}
              aria-label="Select secondary split session"
            >
              {allThreads.map((t) => (
                <option key={t.id} value={t.id}>
                  {t.title}
                </option>
              ))}
            </select>
          ) : editingTitle ? (
            <input
              ref={titleInputRef}
              type="text"
              className="mc-title-input"
              value={titleDraft}
              aria-label="Rename thread"
              onChange={(e) => setTitleDraft(e.target.value)}
              onBlur={() => void commitTitle()}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  void commitTitle();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  setEditingTitle(false);
                }
              }}
            />
          ) : (
            <button
              type="button"
              className="mc-title-btn"
              title="Click to rename thread"
              onClick={startEditingTitle}
            >
              <span className="mc-title truncate">{displayThreadTitle}</span>
            </button>
          )}

          {editingDir ? (
            <div className="mc-dir-editor">
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
              </svg>
              <input
                ref={dirInputRef}
                type="text"
                className="mc-dir-input"
                value={dirDraft}
                placeholder="D:\Path\To\Workspace"
                aria-label="Working directory path"
                onChange={(e) => setDirDraft(e.target.value)}
                onBlur={() => void commitWorkingDir()}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void commitWorkingDir();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    setEditingDir(false);
                  }
                }}
              />
              <button
                type="button"
                className="mc-dir-browse-btn"
                title="Browse for folder…"
                disabled={pickingDir}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => void handleBrowseWorkingDir()}
              >
                {pickingDir ? "…" : "Browse…"}
              </button>
            </div>
          ) : isCustomFolder ? (
            <button
              type="button"
              className="calm-folder-tag"
              title={
                effectiveWorkingDir
                  ? `Workspace: ${effectiveWorkingDir} (click to change)`
                  : "Click to set working directory"
              }
              disabled={!onUpdateThread || savingWorkspace}
              onClick={startEditingDir}
            >
              <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
              </svg>
              <span className="truncate">{workingDirBasename}</span>
            </button>
          ) : null}

          {isAutomationThread && (
            <span
              className="mc-specialist-pill"
              title={
                threadAgent?.description
                  ? `${threadAgent.name} (@${thread.agent_id}) — ${threadAgent.description}`
                  : `Specialist agent: @${thread.agent_id}`
              }
            >
              <span className="mc-specialist-pill-dot" aria-hidden="true" />
              <span className="mc-specialist-pill-handle">@{thread.agent_id}</span>
              <span className="mc-specialist-pill-sep" aria-hidden="true">·</span>
              <span className="mc-specialist-pill-role">Specialist</span>
            </span>
          )}

          {pendingApprovals.length > 0 && (
            <span className="header-warn-pill">
              {pendingApprovals.length} approval{pendingApprovals.length > 1 ? "s" : ""}
            </span>
          )}
        </div>

        <div className="mc-header-right">
          {!activeRun && !sending && isAutomationThread ? (
            <button
              key="header-run-btn"
              type="button"
              className="header-ghost-btn"
              disabled={isBusy}
              onClick={() => void onTriggerAgent(thread.agent_id, dryRunMode)}
              title={dryRunMode ? "Re-run automation in dry-run mode" : "Re-run automation in a fresh thread"}
            >
              Re-run
            </button>
          ) : null}

          {showWorkHeaderButton && (
            <button
              type="button"
              className={`calm-work-pill ${linkedWorkOpen ? "is-active" : ""} ${
                linkedWorkPendingInputCount > 0 ? "has-input" : ""
              }`}
              aria-pressed={linkedWorkOpen}
              title="Toggle Linked Work rail (Missions, Swarms & Subagents)"
              onClick={onToggleLinkedWork}
            >
              {linkedWorkActiveCount > 0 && (
                <span className="mc-work-live-dot" aria-hidden="true" />
              )}
              <span>Work</span>
              {linkedWorkCount > 0 && (
                <span className="mc-work-count">{linkedWorkCount}</span>
              )}
              {linkedWorkPendingInputCount > 0 && (
                <span className="mc-work-input-badge">
                  {linkedWorkPendingInputCount} Input
                </span>
              )}
            </button>
          )}

          {isSecondaryPane && onCloseSplit && (
            <button
              type="button"
              className="mc-icon-btn"
              title="Close secondary pane"
              aria-label="Close secondary pane"
              onClick={onCloseSplit}
            >
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <line x1="18" y1="6" x2="6" y2="18" />
                <line x1="6" y1="6" x2="18" y2="18" />
              </svg>
            </button>
          )}

          {!isSecondaryPane && (
            <BrowserHeaderTrigger
              stageOpen={browserStageOpen}
              running={browserRunning}
              isAgentBrowsing={browserIsAgentBrowsing}
              activeDomain={browserActiveDomain}
              liveActionLabel={browserLiveActionLabel}
              needsHumanControl={browserNeedsHumanControl}
              handoffReason={browserHandoffReason}
              controlOwner={browserControlOwner}
            />
          )}

          <div className="calm-overflow-wrap" ref={headerMenuRef}>
            <button
              type="button"
              className={`calm-overflow-btn ${headerMenuOpen ? "open" : ""}`}
              aria-label="Thread options"
              aria-haspopup="menu"
              aria-expanded={headerMenuOpen}
              title="Thread options"
              onClick={() => {
                setOpenPopover(null);
                setPlusView("root");
                setHeaderMenuOpen((prev) => !prev);
              }}
            >
              <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                <circle cx="5" cy="12" r="1.75" />
                <circle cx="12" cy="12" r="1.75" />
                <circle cx="19" cy="12" r="1.75" />
              </svg>
            </button>

            {headerMenuOpen && (
              <div className="calm-overflow-menu" role="menu" aria-label="Thread options">
                <button
                  type="button"
                  role="menuitemcheckbox"
                  aria-checked={!cleanComms}
                  className={`calm-menu-item ${!cleanComms ? "is-active" : ""}`}
                  onClick={() => {
                    toggleCleanComms();
                    setHeaderMenuOpen(false);
                  }}
                >
                  <span className="calm-menu-item-left">
                    <span className="calm-menu-item-icon" aria-hidden="true">
                      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                        <line x1="8" y1="6" x2="21" y2="6" />
                        <line x1="8" y1="12" x2="21" y2="12" />
                        <line x1="8" y1="18" x2="21" y2="18" />
                        <line x1="3" y1="6" x2="3.01" y2="6" />
                        <line x1="3" y1="12" x2="3.01" y2="12" />
                        <line x1="3" y1="18" x2="3.01" y2="18" />
                      </svg>
                    </span>
                    <span>Show raw tool steps</span>
                  </span>
                  {!cleanComms && <span className="calm-menu-check" aria-hidden="true">✓</span>}
                </button>

                {onPromoteToMission && (
                  <button
                    type="button"
                    role="menuitem"
                    className="calm-menu-item"
                    disabled={messages.length === 0}
                    title={
                      messages.length === 0
                        ? "Send a message first to promote this thread to a Mission"
                        : "Promote this thread into a bounded async Mission"
                    }
                    onClick={() => {
                      setHeaderMenuOpen(false);
                      onPromoteToMission();
                    }}
                  >
                    <span className="calm-menu-item-left">
                      <span className="calm-menu-item-icon" aria-hidden="true">
                        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                          <circle cx="12" cy="12" r="9" />
                          <circle cx="12" cy="12" r="5" />
                          <circle cx="12" cy="12" r="1.5" />
                        </svg>
                      </span>
                      <span>Promote to Mission</span>
                    </span>
                    <span className="calm-menu-item-right" aria-hidden="true">↗</span>
                  </button>
                )}

                {onUpdateThread && (
                  <button
                    type="button"
                    role="menuitem"
                    className="calm-menu-item"
                    disabled={savingWorkspace}
                    title={
                      effectiveWorkingDir
                        ? `Current folder: ${effectiveWorkingDir}`
                        : "Change working directory"
                    }
                    onClick={() => {
                      setHeaderMenuOpen(false);
                      startEditingDir();
                    }}
                  >
                    <span className="calm-menu-item-left">
                      <span className="calm-menu-item-icon" aria-hidden="true">
                        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                          <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
                        </svg>
                      </span>
                      <span>Workspace folder</span>
                    </span>
                    <span className="calm-menu-item-right truncate">{workingDirBasename}</span>
                  </button>
                )}

                {(!isSecondaryPane && (onToggleSplit || onToggleInspector)) && (
                  <div className="calm-menu-sep" role="separator" />
                )}

                {!isSecondaryPane && onToggleSplit && (
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={splitMode}
                    className={`calm-menu-item ${splitMode ? "is-active" : ""}`}
                    onClick={() => {
                      setHeaderMenuOpen(false);
                      onToggleSplit();
                    }}
                  >
                    <span className="calm-menu-item-left">
                      <span className="calm-menu-item-icon" aria-hidden="true">
                        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                          <rect x="3" y="3" width="18" height="18" rx="2" />
                          <line x1="12" y1="3" x2="12" y2="21" />
                        </svg>
                      </span>
                      <span>Split View</span>
                    </span>
                    {splitMode && <span className="calm-menu-check" aria-hidden="true">✓</span>}
                  </button>
                )}

                {!isSecondaryPane && onToggleInspector && (
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={inspectorOpen}
                    className={`calm-menu-item ${inspectorOpen ? "is-active" : ""}`}
                    onClick={() => {
                      setHeaderMenuOpen(false);
                      onToggleInspector();
                    }}
                  >
                    <span className="calm-menu-item-left">
                      <span className="calm-menu-item-icon" aria-hidden="true">
                        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                          <rect x="3" y="3" width="18" height="18" rx="2" />
                          <line x1="15" y1="3" x2="15" y2="21" />
                        </svg>
                      </span>
                      <span>Telemetry Inspector</span>
                    </span>
                    {inspectorOpen && <span className="calm-menu-check" aria-hidden="true">✓</span>}
                  </button>
                )}
              </div>
            )}
          </div>
        </div>
      </header>

      {linkedSwarmMeta && (
        <div
          className={`mc-swarm-banner status-${linkedSwarmMeta.status}`}
          role="region"
          aria-label="Linked Swarm status"
        >
          <div className="mc-swarm-banner-left">
            <span
              className={`mc-swarm-banner-dot status-${linkedSwarmMeta.status}`}
              aria-hidden="true"
            />
            <span
              className="mc-swarm-banner-title truncate"
              title={linkedSwarmMeta.swarm.goal || linkedSwarmMeta.swarm.title}
            >
              {linkedSwarmMeta.roleLabel}
            </span>
            <span className="mc-swarm-banner-stats">
              {linkedSwarmMeta.statsLabel}
              {linkedSwarmMeta.blockedCount > 0 && (
                <>
                  {" · "}
                  <span className="mc-swarm-banner-stat-warn">
                    {linkedSwarmMeta.blockedCount} waiting approval
                  </span>
                </>
              )}
              {linkedSwarmMeta.errorCount > 0 && (
                <>
                  {" · "}
                  <span className="mc-swarm-banner-stat-err">
                    {linkedSwarmMeta.errorCount} failed
                  </span>
                </>
              )}
            </span>
          </div>
          <div className="mc-swarm-banner-actions">
            {linkedSwarmMeta.hasActiveWorkers && onStopSwarm && (
              <button
                type="button"
                className="mc-swarm-banner-stop"
                disabled={stoppingLinkedSwarm}
                onClick={async () => {
                  if (stoppingLinkedSwarm) return;
                  setStoppingLinkedSwarm(true);
                  try {
                    await onStopSwarm(linkedSwarmMeta.swarm.id);
                  } finally {
                    setStoppingLinkedSwarm(false);
                  }
                }}
                title="Cancel all active workers in this swarm"
              >
                {stoppingLinkedSwarm ? "Stopping…" : "Stop Swarm"}
              </button>
            )}
            {onOpenSwarmBoard && (
              <button
                type="button"
                className="mc-swarm-banner-cta"
                onClick={() => onOpenSwarmBoard(linkedSwarmMeta.swarm.id)}
              >
                Open Swarm Board →
              </button>
            )}
          </div>
        </div>
      )}

      <DragDropOverlay visible={isDragging} />

      {/* Main Scrollable Canvas */}
      <div
        ref={scrollContainerRef}
        onScroll={handleScroll}
        className={`message-list mc-scroll-area ${isEmptyThread ? "is-empty" : ""}`}
      >
        <div className="message-column mc-column">
          {isEmptyThread ? (
            <div className="calm-empty-hero">
              <h1 className="calm-empty-heading" aria-label={dynamicGreeting.fullText}>
                {dynamicGreeting.beforeName}
                {dynamicGreeting.name &&
                  (onSavePreferredName ? (
                    <button
                      type="button"
                      className="mc-empty-name"
                      onClick={openPreferredNameEditor}
                      title="Click to update your preferred name"
                    >
                      {dynamicGreeting.name}
                    </button>
                  ) : (
                    <span className="mc-empty-name-static">{dynamicGreeting.name}</span>
                  ))}
                {dynamicGreeting.afterName}
              </h1>

              {onSavePreferredName && !preferredName && !editingPreferredName && (
                <button
                  type="button"
                  className="calm-empty-name-trigger"
                  onClick={openPreferredNameEditor}
                  title="Set your preferred name for personalized greetings"
                >
                  Set your name
                </button>
              )}

              {editingPreferredName && (
                <form className="mc-empty-name-form" onSubmit={(e) => void commitPreferredName(e)}>
                  <input
                    ref={preferredNameInputRef}
                    type="text"
                    className="mc-empty-name-input"
                    value={preferredNameDraft}
                    maxLength={32}
                    placeholder="What should Jarvis call you?"
                    aria-label="Preferred name"
                    onChange={(e) => setPreferredNameDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Escape") {
                        setEditingPreferredName(false);
                      }
                    }}
                  />
                  <button type="submit" className="mc-empty-name-save">
                    Save
                  </button>
                  <button
                    type="button"
                    className="mc-empty-name-cancel"
                    onClick={() => setEditingPreferredName(false)}
                  >
                    Cancel
                  </button>
                </form>
              )}

              <div className="calm-starter-pills">
                {QUICK_PROMPTS.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    className="calm-starter-pill"
                    title={item.hint}
                    onClick={() => {
                      setDraft(item.prompt);
                      textareaRef.current?.focus();
                    }}
                  >
                    <span className="calm-starter-pill-icon" aria-hidden="true">
                      {item.icon === "code" ? (
                        <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                          <polyline points="16 18 22 12 16 6" />
                          <polyline points="8 6 2 12 8 18" />
                        </svg>
                      ) : item.icon === "git" ? (
                        <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                          <circle cx="18" cy="18" r="3" />
                          <circle cx="6" cy="6" r="3" />
                          <path d="M6 21V9a9 9 0 0 0 9 9" />
                        </svg>
                      ) : item.icon === "review" ? (
                        <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                          <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
                          <polyline points="14 2 14 8 20 8" />
                          <line x1="9" y1="15" x2="15" y2="15" />
                        </svg>
                      ) : (
                        <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                          <circle cx="12" cy="12" r="10" />
                          <line x1="2" y1="12" x2="22" y2="12" />
                          <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
                        </svg>
                      )}
                    </span>
                    <span>{item.label}</span>
                  </button>
                ))}
              </div>
            </div>
          ) : (
            <>
              {(() => {
                const seenThoughtsInTurn = new Set<string>();
                return streamSegments.map((seg, segIdx) => {
                  if (seg.kind === "tool-group") {
                    return (
                      <ToolBatchGroup
                        key={seg.id}
                        tools={seg.tools}
                        cleanComms={cleanComms}
                        onPreviewImage={setLightboxImage}
                        onOpenBrowser={() => browserActions.openStage()}
                      />
                    );
                  }

                  const m = seg.message;
                  if (m.role === "tool") {
                    return (
                      <ToolStepCard
                        key={m.id}
                        message={m}
                        onPreviewImage={setLightboxImage}
                      />
                    );
                  }

                  if (m.role === "user") {
                    seenThoughtsInTurn.clear();
                    return (
                      <div key={m.id} className="mc-user-turn">
                        <div className="mc-user-bubble">
                          {m.attachments && m.attachments.length > 0 && (
                            <MessageAttachments attachments={m.attachments} />
                          )}
                          <div className="msg-user-text">{m.content}</div>
                        </div>
                        <span className="mc-turn-time">
                          {new Date(m.created_at).toLocaleTimeString([], {
                            hour: "2-digit",
                            minute: "2-digit",
                          })}
                        </span>
                      </div>
                    );
                  }

                  const displayReasoning =
                    m.reasoning_text && m.reasoning_text.trim().length > 0
                      ? stripSeenThoughtSections(m.reasoning_text, seenThoughtsInTurn)
                      : "";

                const msgAgentId = m.agent_id?.trim() || null;
                const msgAgent = msgAgentId ? agentById.get(msgAgentId) : undefined;
                const showSpeakerBadge = Boolean(msgAgentId && msgAgentId !== "jarvis");
                const speakerDisplayName = msgAgentId
                  ? msgAgentId === "jarvis"
                    ? "Jarvis"
                    : msgAgent?.name || formatAgentFallbackLabel(msgAgentId)
                  : assistantDisplayName;

                const currSpeaker = msgAgentId || thread?.agent_id?.trim() || "jarvis";
                let isContinuationOfSameSpeaker = false;
                for (let i = segIdx - 1; i >= 0; i -= 1) {
                  const prevSeg = streamSegments[i];
                  if (prevSeg.kind === "tool-group" || prevSeg.message.role === "tool") {
                    continue;
                  }
                  if (prevSeg.message.role === "assistant") {
                    const prevSpeaker =
                      prevSeg.message.agent_id?.trim() || thread?.agent_id?.trim() || "jarvis";
                    isContinuationOfSameSpeaker = prevSpeaker === currSpeaker;
                  }
                  break;
                }

                let hasSubsequentAssistantInTurn = false;
                let hasSubsequentUser = false;
                for (let i = segIdx + 1; i < streamSegments.length; i += 1) {
                  const nextSeg = streamSegments[i];
                  if (nextSeg.kind === "tool-group" || nextSeg.message.role === "tool") {
                    continue;
                  }
                  if (nextSeg.message.role === "user") {
                    hasSubsequentUser = true;
                    break;
                  }
                  if (nextSeg.message.role === "assistant") {
                    hasSubsequentAssistantInTurn = true;
                    break;
                  }
                }
                const isLastAssistantInTurn =
                  !hasSubsequentAssistantInTurn && (hasSubsequentUser || !activeRun);

                return (
                  <article
                    key={m.id}
                    className={`mc-assistant-turn${isContinuationOfSameSpeaker ? " is-continuation" : ""}`}
                  >
                    {!isContinuationOfSameSpeaker && (
                      <div className="mc-assistant-head">
                        <span className="assistant-badge" aria-hidden="true">
                          <svg width="11" height="11" viewBox="0 0 24 24" fill="none">
                            <path
                              d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z"
                              stroke="currentColor"
                              strokeWidth="2"
                            />
                            <circle cx="12" cy="12" r="3" fill="currentColor" />
                          </svg>
                        </span>
                        <span className="mc-assistant-name">{speakerDisplayName}</span>
                        {showSpeakerBadge && msgAgentId && (
                          <span
                            className="mc-speaker-agent-badge"
                            title={
                              msgAgent?.description
                                ? `${msgAgent.name} — ${msgAgent.description}`
                                : `Replied as @${msgAgentId}`
                            }
                          >
                            @{msgAgentId}
                          </span>
                        )}
                        <span className="mc-turn-time">
                          {new Date(m.created_at).toLocaleTimeString([], {
                            hour: "2-digit",
                            minute: "2-digit",
                          })}
                        </span>
                      </div>
                    )}

                    {m.attachments && m.attachments.length > 0 && (() => {
                      const evidenceImages: VisualEvidenceItem[] = [];
                      const nonImageAttachments: AttachmentRecord[] = [];
                      for (const att of m.attachments) {
                        if (isImageAttachment(att) && resolveAttachmentUrl(att)) {
                          evidenceImages.push({
                            attachment: att,
                            caption:
                              (att.label || att.name || "").trim() || "Browser snapshot",
                          });
                        } else {
                          nonImageAttachments.push(att);
                        }
                      }
                      return (
                        <>
                          {evidenceImages.length > 0 && (
                            <VisualEvidenceStrip
                              items={evidenceImages}
                              className="mc-assistant-indent"
                              onPreviewImage={setLightboxImage}
                              onOpenBrowser={() => browserActions.openStage()}
                            />
                          )}
                          {nonImageAttachments.length > 0 && (
                            <MessageAttachments
                              attachments={nonImageAttachments}
                              className="mc-assistant-indent"
                            />
                          )}
                        </>
                      );
                    })()}

                    {displayReasoning.length > 0 && (
                      <div className="mc-assistant-indent">
                        <ThinkingBlock content={displayReasoning} />
                      </div>
                    )}

                    <div className="mc-assistant-body">
                      <MarkdownBody
                        content={m.content}
                        onApprovePlan={
                          thread
                            ? () => {
                                void onSendMessage(
                                  thread.id,
                                  "Approved — please proceed with executing this plan."
                                );
                              }
                            : undefined
                        }
                        onOpenWikiLink={onOpenWikiLink}
                      />
                    </div>

                    {isLastAssistantInTurn && (
                      <div className="mc-assistant-actions mc-assistant-indent">
                        <SpeakButton messageId={m.id} content={m.content} />
                        <DeliverableActions
                          content={m.content}
                          title={thread?.title || "Jarvis Deliverable"}
                          onSaveToWiki={
                            onSaveToWiki
                              ? (c, t) => onSaveToWiki(c, t, thread?.id)
                              : undefined
                          }
                        />
                        <button
                          type="button"
                          className="mc-copy-btn"
                          title="Copy response markdown"
                          onClick={() => void handleCopyMessage(m.id, m.content)}
                        >
                          {copiedMsgId === m.id ? "Copied" : "Copy"}
                        </button>
                      </div>
                    )}
                  </article>
                );
                });
              })()}

              {pendingApprovals.map((approval) => (
                <ApprovalCard
                  key={approval.id}
                  item={approval}
                  variant="inline"
                  onDecide={onDecideApproval}
                  onJumpToThread={
                    approval.parent_thread_id && approval.parent_thread_id !== approval.thread_id
                      ? onOpenThread
                      : undefined
                  }
                />
              ))}

              {pendingClarifications.map((clarification) => (
                <ClarificationCard
                  key={clarification.id}
                  item={clarification}
                  onAnswer={
                    onAnswerClarification ??
                    (async () => {
                      /* noop */
                    })
                  }
                  onJumpToThread={onOpenThread}
                />
              ))}

              {(streamingText || (reasoningText && reasoningText.trim().length > 0)) && (() => {
                const streamingSpeaker =
                  streamingAgentId || thread?.agent_id?.trim() || "jarvis";
                let isStreamingContinuation = false;
                for (let i = streamSegments.length - 1; i >= 0; i -= 1) {
                  const prevSeg = streamSegments[i];
                  if (prevSeg.kind === "tool-group" || prevSeg.message.role === "tool") {
                    continue;
                  }
                  if (prevSeg.message.role === "assistant") {
                    const prevSpeaker =
                      prevSeg.message.agent_id?.trim() || thread?.agent_id?.trim() || "jarvis";
                    isStreamingContinuation = prevSpeaker === streamingSpeaker;
                  }
                  break;
                }
                return (
                  <article
                    className={`mc-assistant-turn msg-streaming${
                      isStreamingContinuation ? " is-continuation" : ""
                    }`}
                    aria-live="polite"
                  >
                    {!isStreamingContinuation && (
                      <div className="mc-assistant-head">
                        <span className="assistant-badge streaming" aria-hidden="true">
                          <svg width="11" height="11" viewBox="0 0 24 24" fill="none">
                            <path
                              d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z"
                              stroke="currentColor"
                              strokeWidth="2"
                            />
                            <circle cx="12" cy="12" r="3" fill="currentColor" />
                          </svg>
                        </span>
                        <span className="mc-assistant-name">{streamingDisplayName}</span>
                        {streamingAgentId && streamingAgentId !== "jarvis" && (
                          <span
                            className="mc-speaker-agent-badge"
                            title={
                              streamingAgent?.description
                                ? `${streamingAgent.name} — ${streamingAgent.description}`
                                : `Responding as @${streamingAgentId}`
                            }
                          >
                            @{streamingAgentId}
                          </span>
                        )}
                        <span className="streaming-label">
                          {streamingText ? "Streaming" : "Thinking"}
                        </span>
                      </div>
                    )}
                    {reasoningText && reasoningText.trim().length > 0 && (
                      <div className="mc-assistant-indent">
                        <ThinkingBlock
                          content={reasoningText}
                          isStreaming={Boolean(activeRun) && !streamingText}
                          hasResponseStarted={Boolean(streamingText)}
                        />
                      </div>
                    )}
                    {streamingText && (
                      <div className="mc-assistant-body">
                        <MarkdownBody content={streamingText} />
                        <span className="stream-cursor" aria-hidden="true" />
                      </div>
                    )}
                  </article>
                );
              })()}

              {subagents.length > 0 &&
                onInspectSubagent &&
                onOpenSubagentMonitor &&
                (!cleanComms ? (
                  <InlineSubagentStrip
                    subagents={subagents}
                    onInspectSubagent={onInspectSubagent}
                    onOpenFullMonitor={onOpenSubagentMonitor}
                  />
                ) : (
                  (() => {
                    const runningSubs = subagents.filter(
                      (s) => s.status.toLowerCase() === "running"
                    );
                    if (runningSubs.length === 0) return null;
                    return (
                      <div className="mc-clean-live-strip" role="status" aria-live="polite">
                        <div className="mc-clean-live-left">
                          <span className="live-pulse-dot" aria-hidden="true" />
                          <span className="mc-clean-live-text truncate">
                            {runningSubs.length === 1
                              ? `Subagent ${runningSubs[0].display_name || runningSubs[0].name} running…`
                              : `${runningSubs.length} subagents running in background…`}
                          </span>
                        </div>
                        <button
                          type="button"
                          className="mc-clean-live-toggle"
                          onClick={() =>
                            onToggleLinkedWork
                              ? onToggleLinkedWork()
                              : onInspectSubagent(runningSubs[0].id)
                          }
                        >
                          Inspect
                        </button>
                      </div>
                    );
                  })()
                ))}

              {activeRun &&
                (cleanComms && !liveTraceExpanded ? (
                  <CleanLiveStatusStrip
                    activeRun={activeRun}
                    agentTitle={streamingDisplayName}
                    tasks={liveTasks}
                    threadEvents={liveEvents}
                    onExpandTrace={() => setLiveTraceExpanded(true)}
                  />
                ) : (
                  <LiveActivityCard
                    activeRun={activeRun}
                    agentTitle={streamingDisplayName}
                    tasks={liveTasks}
                    threadEvents={liveEvents}
                    reasoningText={reasoningText}
                    onOpenThread={onOpenThread}
                  />
                ))}
            </>
          )}
          <div ref={bottomRef} />
        </div>
      </div>

      {/* Floating Scroll-to-Latest Pill */}
      {showJumpBottom && (
        <div className="mc-jump-wrap">
          <button
            type="button"
            className="mc-jump-btn"
            onClick={scrollToLatest}
            aria-label="Jump to latest message"
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
              <line x1="12" y1="5" x2="12" y2="19" />
              <polyline points="19 12 12 19 5 12" />
            </svg>
            <span>Jump to latest</span>
          </button>
        </div>
      )}

      {/* Grok-Style Calm Composer (4 Controls) */}
      <div className="composer-dock mc-composer-dock">
        {!isSecondaryPane && browserNeedsHumanControl && !browserStageOpen && (
          <div className="calm-browser-handoff-dock" role="status">
            <span className="calm-browser-dot is-amber" aria-hidden="true" />
            <span className="calm-browser-handoff-dock-text truncate">
              {browserHandoffReason || "Jarvis is waiting for you in the integrated browser"}
            </span>
            <button
              type="button"
              className="calm-browser-handoff-dock-btn is-primary"
              onClick={() => browserActions.openStage()}
            >
              Open Live Browser
            </button>
            <button
              type="button"
              className="calm-browser-handoff-dock-btn"
              onClick={() => void browserActions.handBack()}
            >
              Hand Back
            </button>
          </div>
        )}
        {voiceModeActive && (
          <div style={{ width: "100%", maxWidth: "780px", margin: "0 auto" }}>
            <VoiceModeOverlay
              active={voiceModeActive}
              onClose={() => setVoiceModeActive(false)}
              onSendMessage={handleVoiceSendMessage}
              onInsertDraft={handleDictationTranscript}
              isBusy={isBusy}
              streamingText={streamingText}
              lastAssistantMessage={latestAssistantMessage}
              pendingApproval={pendingApprovals[0] ?? null}
              onDecideApproval={handleVoiceApprovalDecision}
              onCancelRun={
                onCancelRun
                  ? () => onCancelRun(activeRun?.id ?? "", thread.id)
                  : undefined
              }
              onPromoteToMission={
                onPromoteToMission
                  ? async () => {
                      onPromoteToMission();
                    }
                  : undefined
              }
              voiceStatus={voiceStatus}
            />
          </div>
        )}

        {currentQueue.length > 0 && (
          <div className="calm-queue-strip" aria-live="polite" aria-label="Queued follow-up messages">
            <div className="calm-queue-header">
              <span className="calm-queue-dot" aria-hidden="true" />
              <span className="calm-queue-label">
                Queued ({currentQueue.length}) · sends automatically when {streamingDisplayName} finishes
              </span>
            </div>
            <div className="calm-queue-list">
              {currentQueue.map((item) => (
                <div key={item.id} className="calm-queue-item">
                  <span className="calm-queue-text" title={item.content}>
                    {item.targetAgentId ? `@${item.targetAgentId} ` : ""}
                    {item.content}
                  </span>
                  <div className="calm-queue-actions">
                    <button
                      type="button"
                      className="calm-queue-btn"
                      onClick={() => handleEditQueuedDraft(item.id)}
                    >
                      Edit
                    </button>
                    <button
                      type="button"
                      className="calm-queue-btn is-remove"
                      aria-label="Remove queued follow-up"
                      title="Remove queued follow-up"
                      onClick={() => handleRemoveQueuedDraft(item.id)}
                    >
                      ×
                    </button>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

        <form
          className="composer-card mc-composer-card calm-composer-card"
          style={{ position: "relative" }}
          onSubmit={handleSubmit}
        >
          <WorkspaceMentionPopover
            open={Boolean(mentionMatch && !isBusy)}
            query={mentionMatch?.query ?? ""}
            workingDirectory={effectiveWorkingDir}
            agents={agents}
            onSelect={handleSelectWorkspaceMention}
            onClose={() => setMentionMatch(null)}
          />

          {(selectedTargetAgent || swarmMode || dryRunMode) && (
            <div className="mc-target-agent-bar">
              {selectedTargetAgent && (
                <span
                  className="mc-target-agent-pill"
                  title={selectedTargetAgent.description || `Next message routes to @${selectedTargetAgent.id}`}
                >
                  <span className="mc-target-agent-dot" aria-hidden="true" />
                  <span className="mc-target-agent-label">Routing to</span>
                  <span className="mc-target-agent-handle">@{selectedTargetAgent.id}</span>
                  {selectedTargetAgent.name &&
                    selectedTargetAgent.name.trim().toLowerCase() !==
                      selectedTargetAgent.id.trim().toLowerCase() && (
                      <span className="mc-target-agent-name">· {selectedTargetAgent.name}</span>
                    )}
                  <button
                    type="button"
                    className="mc-target-agent-clear"
                    title={`Clear @${selectedTargetAgent.id} routing`}
                    aria-label={`Remove routing to @${selectedTargetAgent.id}`}
                    disabled={isBusy}
                    onClick={() => {
                      setSelectedTargetAgent(null);
                      textareaRef.current?.focus();
                    }}
                  >
                    ×
                  </button>
                </span>
              )}
              {swarmMode && (
                <span
                  className="mc-swarm-mode-pill"
                  title="Your next prompt will launch a coordinated multi-agent Swarm"
                >
                  <span className="mc-swarm-mode-dot" aria-hidden="true" />
                  <span className="mc-swarm-mode-label">Swarm Mode</span>
                  <span className="mc-swarm-mode-desc">· Splits work across parallel agents</span>
                  <button
                    type="button"
                    className="mc-target-agent-clear"
                    title="Turn off Swarm Mode"
                    aria-label="Turn off Swarm Mode"
                    disabled={isBusy}
                    onClick={() => {
                      setSwarmMode(false);
                      textareaRef.current?.focus();
                    }}
                  >
                    ×
                  </button>
                </span>
              )}
              {dryRunMode && (
                <span
                  className="calm-dry-chip"
                  title="Dry run enabled — mutating tools are simulated"
                >
                  <span>Dry run</span>
                  <button
                    type="button"
                    className="mc-target-agent-clear"
                    title="Disable dry run mode"
                    aria-label="Disable dry run mode"
                    onClick={() => setDryRunMode(false)}
                  >
                    ×
                  </button>
                </span>
              )}
            </div>
          )}

          <AttachmentChips
            attachments={pendingAttachments}
            onRemove={removePendingAttachment}
            error={attachmentError}
            onClearError={() => setAttachmentError(null)}
            disabled={isBusy}
          />

          <textarea
            ref={textareaRef}
            rows={1}
            className="composer-textarea mc-textarea"
            placeholder={
              voiceModeActive
                ? "Voice active — speak or type…"
                : activeRun?.status === "waiting_approval"
                  ? "Waiting for approval above — or queue a follow-up…"
                  : activeRun?.status === "waiting_input"
                    ? "Waiting for your answer above — or queue a follow-up…"
                    : isBusy
                      ? `Queue a follow-up while ${streamingDisplayName} works…`
                      : swarmMode
                        ? "Describe a goal to launch a Swarm…"
                        : selectedTargetAgent
                          ? `Message @${selectedTargetAgent.id}…`
                          : `Message ${assistantDisplayName}…`
            }
            value={draft}
            onChange={(e) => {
              const nextVal = e.target.value;
              setDraft(nextVal);
              syncMentionState(nextVal, e.target.selectionStart);
            }}
            onClick={(e) => {
              const el = e.currentTarget;
              syncMentionState(el.value, el.selectionStart);
            }}
            onKeyUp={(e) => {
              if (["ArrowUp", "ArrowDown", "Enter", "Tab", "Escape"].includes(e.key)) return;
              const el = e.currentTarget;
              syncMentionState(el.value, el.selectionStart);
            }}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
          />

          <div className="composer-footer calm-composer-footer" ref={composerControlsRef}>
            <div className="calm-controls-left">
              {/* Control #1: Single `+` Popover Trigger */}
              <div className="mc-pop-wrap">
                <button
                  type="button"
                  className={`calm-plus-btn ${openPopover === "plus" ? "open" : ""}`}
                  aria-label="Attachments, tools, and session options"
                  aria-haspopup="menu"
                  aria-expanded={openPopover === "plus"}
                  title="Attach, tools, mode, permissions & swarm"
                  onClick={() => {
                    setHeaderMenuOpen(false);
                    setOpenPopover((cur) => {
                      const next = cur === "plus" ? null : "plus";
                      if (next === "plus") setPlusView("root");
                      return next;
                    });
                  }}
                >
                  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                    <line x1="12" y1="5" x2="12" y2="19" />
                    <line x1="5" y1="12" x2="19" y2="12" />
                  </svg>
                  {hasComposerCustomizations && (
                    <span
                      className={`calm-plus-dot ${hasWarnComposerCustomizations ? "is-warn" : ""}`}
                      aria-hidden="true"
                    />
                  )}
                </button>

                {openPopover === "plus" && (
                  <div
                    className="calm-plus-popover"
                    role="menu"
                    aria-label="Composer options"
                  >
                    {plusView === "root" && (
                      <>
                        <button
                          type="button"
                          role="menuitem"
                          className="calm-menu-item"
                          disabled={isBusy || pendingAttachments.length >= MAX_ATTACHMENTS}
                          onClick={() => {
                            setOpenPopover(null);
                            setPlusView("root");
                            fileInputRef.current?.click();
                          }}
                        >
                          <span className="calm-menu-item-left">
                            <span className="calm-menu-item-icon" aria-hidden="true">
                              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                                <path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48" />
                              </svg>
                            </span>
                            <span>Attach files or images</span>
                          </span>
                          {pendingAttachments.length > 0 && (
                            <span className="calm-menu-item-right">
                              <span className="calm-menu-value is-accent">
                                {pendingAttachments.length} queued
                              </span>
                            </span>
                          )}
                        </button>

                        <div className="calm-menu-sep" role="separator" />

                        <button
                          type="button"
                          role="menuitem"
                          className="calm-menu-item"
                          onClick={() => setPlusView("tools")}
                        >
                          <span className="calm-menu-item-left">
                            <span className="calm-menu-item-icon" aria-hidden="true">
                              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                                <rect x="3" y="3" width="7" height="7" rx="1" />
                                <rect x="14" y="3" width="7" height="7" rx="1" />
                                <rect x="14" y="14" width="7" height="7" rx="1" />
                                <rect x="3" y="14" width="7" height="7" rx="1" />
                              </svg>
                            </span>
                            <span>Tools & MCPs</span>
                          </span>
                          <span className="calm-menu-item-right">
                            <span
                              className={`calm-menu-value ${
                                dryRunMode
                                  ? "is-warn"
                                  : enabledMcpCount > 0
                                    ? "is-accent"
                                    : ""
                              }`}
                            >
                              {enabledMcpCount > 0 ? `${enabledMcpCount} active` : "Default"}
                            </span>
                            <span className="calm-menu-chevron" aria-hidden="true">›</span>
                          </span>
                        </button>

                        <button
                          type="button"
                          role="menuitem"
                          className="calm-menu-item"
                          disabled={!onUpdateThread || savingWorkspace}
                          onClick={() => setPlusView("mode")}
                        >
                          <span className="calm-menu-item-left">
                            <span className="calm-menu-item-icon" aria-hidden="true">
                              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                                {agentMode === "plan" ? (
                                  <>
                                    <path d="M9 5H7a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-2" />
                                    <rect x="9" y="3" width="6" height="4" rx="1" />
                                  </>
                                ) : agentMode === "autopilot" ? (
                                  <polygon points="13 2 3 14 12 14 11 22 21 10 12 10 13 2" />
                                ) : (
                                  <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
                                )}
                              </svg>
                            </span>
                            <span>Mode</span>
                          </span>
                          <span className="calm-menu-item-right">
                            <span
                              className={`calm-menu-value ${
                                agentMode === "autopilot"
                                  ? "is-warn"
                                  : agentMode !== "interactive"
                                    ? "is-accent"
                                    : ""
                              }`}
                            >
                              {currentModeMeta.label}
                            </span>
                            <span className="calm-menu-chevron" aria-hidden="true">›</span>
                          </span>
                        </button>

                        <button
                          type="button"
                          role="menuitem"
                          className="calm-menu-item"
                          disabled={!onUpdateThread || savingWorkspace}
                          onClick={() => setPlusView("permissions")}
                        >
                          <span className="calm-menu-item-left">
                            <span className="calm-menu-item-icon" aria-hidden="true">
                              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                                <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                              </svg>
                            </span>
                            <span>Permissions</span>
                          </span>
                          <span className="calm-menu-item-right">
                            <span
                              className={`calm-menu-value ${
                                permissionMode === "allow-all"
                                  ? "is-warn"
                                  : permissionMode !== "manual"
                                    ? "is-accent"
                                    : ""
                              }`}
                            >
                              {currentPermMeta.label}
                            </span>
                            <span className="calm-menu-chevron" aria-hidden="true">›</span>
                          </span>
                        </button>

                        <div className="calm-menu-sep" role="separator" />

                        <button
                          type="button"
                          role="menuitem"
                          className={`calm-menu-item ${browserStageOpen ? "is-active" : ""}`}
                          onClick={() => {
                            setOpenPopover(null);
                            setPlusView("root");
                            if (browserNeedsHumanControl && !browserStageOpen) {
                              browserActions.openStage();
                            } else {
                              browserActions.toggleStage();
                            }
                          }}
                        >
                          <span className="calm-menu-item-left">
                            <span className="calm-menu-item-icon" aria-hidden="true">
                              <GlobeIcon size={14} />
                            </span>
                            <span>Live Browser</span>
                          </span>
                          <span className="calm-menu-item-right">
                            {browserNeedsHumanControl ? (
                              <>
                                <span
                                  className="calm-menu-status-dot is-warn"
                                  aria-hidden="true"
                                />
                                <span className="calm-menu-value is-warn">Needs input</span>
                              </>
                            ) : browserIsAgentBrowsing ? (
                              <>
                                <span
                                  className="calm-menu-status-dot is-live"
                                  aria-hidden="true"
                                />
                                <span className="calm-menu-value is-live">Live</span>
                              </>
                            ) : browserStageOpen ? (
                              <span className="calm-menu-check" aria-hidden="true">✓</span>
                            ) : browserRunning ? (
                              <>
                                <span
                                  className="calm-menu-status-dot is-live"
                                  aria-hidden="true"
                                />
                                <span className="calm-menu-value">Running</span>
                              </>
                            ) : null}
                          </span>
                        </button>

                        <button
                          type="button"
                          role="menuitemcheckbox"
                          aria-checked={swarmMode}
                          className={`calm-menu-item ${swarmMode ? "is-active" : ""}`}
                          disabled={isBusy}
                          onClick={() => {
                            setOpenPopover(null);
                            setPlusView("root");
                            setSwarmMode((prev) => {
                              const next = !prev;
                              if (next) setSelectedTargetAgent(null);
                              return next;
                            });
                            textareaRef.current?.focus();
                          }}
                        >
                          <span className="calm-menu-item-left">
                            <span className="calm-menu-item-icon" aria-hidden="true">
                              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                                <circle cx="12" cy="5" r="2.5" />
                                <circle cx="5" cy="18" r="2.5" />
                                <circle cx="19" cy="18" r="2.5" />
                                <line x1="10.8" y1="7.2" x2="6.2" y2="15.8" />
                                <line x1="13.2" y1="7.2" x2="17.8" y2="15.8" />
                                <line x1="7.5" y1="18" x2="16.5" y2="18" />
                              </svg>
                            </span>
                            <span>Launch Swarm</span>
                          </span>
                          <span className="calm-menu-item-right">
                            {swarmMode ? (
                              <span className="calm-menu-check" aria-hidden="true">✓</span>
                            ) : (
                              <span className="calm-menu-value">/swarm</span>
                            )}
                          </span>
                        </button>

                        {onPromoteToMission && messages.length > 0 && (
                          <button
                            type="button"
                            role="menuitem"
                            className="calm-menu-item"
                            onClick={() => {
                              setOpenPopover(null);
                              setPlusView("root");
                              onPromoteToMission();
                            }}
                          >
                            <span className="calm-menu-item-left">
                              <span className="calm-menu-item-icon" aria-hidden="true">
                                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                                  <circle cx="12" cy="12" r="9" />
                                  <circle cx="12" cy="12" r="5" />
                                  <circle cx="12" cy="12" r="1.5" />
                                </svg>
                              </span>
                              <span>Promote to Mission</span>
                            </span>
                            <span className="calm-menu-item-right" aria-hidden="true">↗</span>
                          </button>
                        )}
                      </>
                    )}

                    {plusView === "tools" && (
                      <>
                        <div className="calm-pop-back-head">
                          <button
                            type="button"
                            className="calm-pop-back-btn"
                            onClick={() => setPlusView("root")}
                          >
                            <span aria-hidden="true">←</span>
                            <span>Tools & MCPs</span>
                          </button>
                          <span className="calm-pop-back-meta">
                            {harnessLabel} · {harnessToolsCount}
                          </span>
                        </div>

                        <div className="calm-pop-scroll">
                          {integrations.length > 0 && (
                            <div className="mc-pop-section">
                              <div className="mc-pop-section-label">MCP Servers</div>
                              {integrations.map((server) => {
                                const isEnabled = enabledMcpSet.has(server.id);
                                return (
                                  <button
                                    key={server.id}
                                    type="button"
                                    role="menuitemcheckbox"
                                    aria-checked={isEnabled}
                                    disabled={!onUpdateThread || savingWorkspace}
                                    className={`mc-pop-toggle-row ${isEnabled ? "on" : ""}`}
                                    onClick={() => void handleToggleMcpServer(server.id)}
                                  >
                                    <div className="mc-pop-toggle-info">
                                      <span className="mc-pop-toggle-name">{server.name}</span>
                                      {server.description && (
                                        <span className="mc-pop-opt-desc truncate">
                                          {server.description}
                                        </span>
                                      )}
                                    </div>
                                    <span className={`mc-mini-switch ${isEnabled ? "on" : ""}`} />
                                  </button>
                                );
                              })}
                            </div>
                          )}

                          <div className="mc-pop-section">
                            <button
                              type="button"
                              role="menuitemcheckbox"
                              aria-checked={dryRunMode}
                              className={`mc-pop-toggle-row ${dryRunMode ? "on" : ""}`}
                              onClick={() => setDryRunMode((prev) => !prev)}
                            >
                              <div className="mc-pop-toggle-info">
                                <span className="mc-pop-toggle-name">Dry run mode</span>
                                <span className="mc-pop-opt-desc">
                                  Simulate mutating tools with zero side effects
                                </span>
                              </div>
                              <span className={`mc-mini-switch ${dryRunMode ? "on" : ""}`} />
                            </button>
                          </div>
                        </div>
                      </>
                    )}

                    {plusView === "mode" && (
                      <>
                        <div className="calm-pop-back-head">
                          <button
                            type="button"
                            className="calm-pop-back-btn"
                            onClick={() => setPlusView("root")}
                          >
                            <span aria-hidden="true">←</span>
                            <span>Agent mode</span>
                          </button>
                        </div>

                        {AGENT_MODE_OPTIONS.map((opt) => (
                          <button
                            key={opt.value}
                            type="button"
                            role="menuitemradio"
                            aria-checked={agentMode === opt.value}
                            className={`mc-pop-option ${agentMode === opt.value ? "selected" : ""}`}
                            onClick={() => void handleAgentModeChange(opt.value)}
                          >
                            <div className="mc-pop-opt-head">
                              <span>{opt.label}</span>
                              {agentMode === opt.value && <span className="mc-check">✓</span>}
                            </div>
                            <span className="mc-pop-opt-desc">{opt.desc}</span>
                          </button>
                        ))}
                      </>
                    )}

                    {plusView === "permissions" && (
                      <>
                        <div className="calm-pop-back-head">
                          <button
                            type="button"
                            className="calm-pop-back-btn"
                            onClick={() => setPlusView("root")}
                          >
                            <span aria-hidden="true">←</span>
                            <span>Tool permissions</span>
                          </button>
                        </div>

                        {PERMISSION_MODE_OPTIONS.map((opt) => (
                          <button
                            key={opt.value}
                            type="button"
                            role="menuitemradio"
                            aria-checked={permissionMode === opt.value}
                            className={`mc-pop-option ${permissionMode === opt.value ? "selected" : ""}`}
                            onClick={() => void handlePermissionChange(opt.value)}
                          >
                            <div className="mc-pop-opt-head">
                              <span>{opt.label}</span>
                              {permissionMode === opt.value && <span className="mc-check">✓</span>}
                            </div>
                            <span className="mc-pop-opt-desc">{opt.desc}</span>
                          </button>
                        ))}
                      </>
                    )}
                  </div>
                )}
              </div>

              {/* Control #2: Single Compact Model Pill */}
              {onSelectProvider && (
                <ProviderSwitcher
                  connected={connected}
                  fallbackProviderName={providerName}
                  providersStatus={providersStatus}
                  switching={switchingProvider}
                  refreshing={refreshingProviders}
                  placement="up"
                  onSelectProvider={onSelectProvider}
                  onRefreshProviders={onRefreshProviders}
                />
              )}
            </div>

            <div className="calm-controls-right">
              <ThreadUsagePill
                usage={threadUsage}
                open={openPopover === "usage"}
                onToggle={() => {
                  setHeaderMenuOpen(false);
                  setOpenPopover((cur) => (cur === "usage" ? null : "usage"));
                }}
              />

              <input
                ref={fileInputRef}
                type="file"
                accept={ACCEPT_ATTRIBUTE}
                multiple
                className="sr-only-input"
                onChange={handleFileChange}
              />

              {/* Control #3: Single Unified Voice Trigger */}
              <button
                type="button"
                className={`calm-voice-btn ${voiceModeActive ? "active" : ""}`}
                title={voiceModeActive ? "Close Voice & Dictation" : "Voice & Dictation (Turn-Based or Live)"}
                aria-label={voiceModeActive ? "Close Voice Mode" : "Open Voice Mode"}
                aria-pressed={voiceModeActive}
                onClick={() => setVoiceModeActive((prev) => !prev)}
              >
                {voiceModeActive ? (
                  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                    <line x1="4" y1="10" x2="4" y2="14" />
                    <line x1="8" y1="6" x2="8" y2="18" />
                    <line x1="12" y1="3" x2="12" y2="21" />
                    <line x1="16" y1="7" x2="16" y2="17" />
                    <line x1="20" y1="10" x2="20" y2="14" />
                  </svg>
                ) : (
                  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                    <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" />
                    <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                    <line x1="12" y1="19" x2="12" y2="22" />
                  </svg>
                )}
              </button>

              {/* Control #4: Queue (when typing while busy) + Send / Stop Button */}
              {(activeRun || sending) && onCancelRun ? (
                <>
                  {(draft.trim() || pendingAttachments.some((a) => !a.error)) && (
                    <button
                      key="composer-queue-btn"
                      type="submit"
                      className="calm-queue-submit-btn"
                      disabled={hasUploadingAttachments}
                      title="Queue follow-up to send automatically when current run finishes (Enter)"
                      aria-label="Queue follow-up message"
                    >
                      Queue
                    </button>
                  )}
                  <button
                    key="composer-stop-btn"
                    type="button"
                    className="composer-circle-btn composer-stop-btn"
                    disabled={cancelling || !stopArmed}
                    onClick={() => void onCancelRun(activeRun?.id ?? "", thread.id)}
                    title={cancelling ? "Stopping..." : "Stop active run"}
                    aria-label="Stop active run"
                  >
                    <svg width="12" height="12" viewBox="0 0 24 24" fill="currentColor">
                      <rect x="5" y="5" width="14" height="14" rx="2" />
                    </svg>
                  </button>
                </>
              ) : (
                <button
                  key="composer-send-btn"
                  type="submit"
                  className={`composer-circle-btn composer-send-btn ${swarmMode ? "is-swarm" : ""}`}
                  disabled={
                    isBusy ||
                    hasUploadingAttachments ||
                    (!draft.trim() && pendingAttachments.filter((a) => !a.error).length === 0)
                  }
                  title={
                    hasUploadingAttachments
                      ? "Waiting for attachment upload to finish…"
                      : swarmMode
                        ? "Launch Swarm"
                        : "Send message (Enter)"
                  }
                  aria-label={swarmMode ? "Launch Swarm" : "Send message"}
                >
                  <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round">
                    <line x1="12" y1="19" x2="12" y2="5" />
                    <polyline points="5 12 12 5 19 12" />
                  </svg>
                </button>
              )}
            </div>
          </div>
        </form>
      </div>

      {lightboxImage && (
        <div
          className="lightbox-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="Screenshot preview"
          onClick={() => setLightboxImage(null)}
        >
          <div className="lightbox-content" onClick={(e) => e.stopPropagation()}>
            <div className="lightbox-header">
              <span>{lightboxImage.label || lightboxImage.name || "Screenshot"}</span>
              <div className="calm-lightbox-actions">
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  onClick={() => {
                    setLightboxImage(null);
                    browserActions.openStage();
                  }}
                >
                  Open Browser
                </button>
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  onClick={() => setLightboxImage(null)}
                >
                  Close (Esc)
                </button>
              </div>
            </div>
            <img
              src={resolveAttachmentUrl(lightboxImage)}
              alt={lightboxImage.label || lightboxImage.name || "Full screenshot"}
              className="lightbox-img"
            />
          </div>
        </div>
      )}
    </div>
  );
};
