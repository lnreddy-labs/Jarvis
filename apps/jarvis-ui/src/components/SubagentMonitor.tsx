import React, { Suspense, lazy, useCallback, useEffect, useMemo, useState } from "react";
import type {
  AgentSummary,
  ApprovalRecord,
  MessageRecord,
  SubagentRunRecord,
  SubagentToolCallRecord,
  SwarmRecord,
  ThreadRecord,
} from "../types/jarvis";
import { jarvisClient, type ApprovalDecisionPayload } from "../lib/client";
import {
  formatCompactNumber,
  formatCredits,
  formatExactTokens,
  formatPremiumRequests,
  formatTokens as formatUsageTokens,
  getCreditBadgeText,
} from "../lib/usage";
import { MarkdownBody } from "./MarkdownBody";
import {
  AssistantHexBadge,
  CollapsiblePromptBubble,
  ThreadThinkingBlock,
} from "./swarm/SwarmPrimitives";
import { ToolStepCard } from "./ToolStepCard";
import "./SwarmBoard.css";

const SwarmBoard = lazy(() =>
  import("./SwarmBoard").then((m) => ({ default: m.SwarmBoard }))
);

function formatDurationMs(ms?: number | null): string {
  if (ms === undefined || ms === null || Number.isNaN(ms)) return "—";
  if (ms < 1000) return `${Math.max(0, Math.round(ms))}ms`;
  const totalSec = ms / 1000;
  if (totalSec < 60) return `${totalSec.toFixed(1)}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = Math.floor(totalSec % 60);
  return `${mins}m ${secs.toString().padStart(2, "0")}s`;
}

function formatTokens(tokens?: number | null): string {
  return formatUsageTokens(tokens);
}

function summarizeToolArgs(args: unknown): string | null {
  if (!args || typeof args !== "object") return null;
  const rec = args as Record<string, unknown>;
  const candidates = [
    rec.description,
    rec.command,
    rec.path,
    rec.file_path,
    rec.pattern,
    rec.query,
    rec.url,
    rec.prompt,
  ];
  for (const val of candidates) {
    if (typeof val === "string" && val.trim()) {
      const cleaned = val.trim().replace(/\s+/g, " ");
      return cleaned.length > 96 ? `${cleaned.slice(0, 96)}…` : cleaned;
    }
  }
  return null;
}

function normalizeStatus(status: string): "running" | "completed" | "failed" | "canceled" {
  const s = status.toLowerCase();
  if (s === "running") return "running";
  if (s === "failed") return "failed";
  if (s === "canceled" || s === "cancelled") return "canceled";
  return "completed";
}

function useLiveNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const id = window.setInterval(() => setNow(Date.now()), 300);
    return () => window.clearInterval(id);
  }, [active]);
  return now;
}

function effectiveDurationMs(rec: SubagentRunRecord, nowMs: number): number | null {
  if (normalizeStatus(rec.status) === "running") {
    const start = Date.parse(rec.started_at);
    return Number.isNaN(start) ? null : Math.max(0, nowMs - start);
  }
  if (typeof rec.duration_ms === "number") return rec.duration_ms;
  if (rec.finished_at) {
    const start = Date.parse(rec.started_at);
    const end = Date.parse(rec.finished_at);
    if (!Number.isNaN(start) && !Number.isNaN(end)) {
      return Math.max(0, end - start);
    }
  }
  return null;
}

const StatusBadge: React.FC<{ status: string }> = ({ status }) => {
  const norm = normalizeStatus(status);
  const label =
    norm === "running"
      ? "Running"
      : norm === "failed"
        ? "Failed"
        : norm === "canceled"
          ? "Canceled"
          : "Completed";
  return (
    <span className={`subagent-status-pill status-${norm}`}>
      <span className={`subagent-dot dot-${norm}`} />
      <span>{label}</span>
    </span>
  );
};

function subagentToolToMessage(
  call: SubagentToolCallRecord,
  threadId: string
): MessageRecord {
  const content =
    call.status === "failed"
      ? JSON.stringify({
          ok: false,
          error: call.error || call.result_preview || "Tool call failed",
          ...(call.result_preview && call.error ? { output: call.result_preview } : {}),
        })
      : call.result_preview || JSON.stringify({ ok: true, summary: "completed" });

  return {
    id: call.tool_call_id,
    thread_id: threadId,
    role: "tool",
    tool_name: call.tool_name,
    tool_args: call.arguments,
    content,
    created_at: call.finished_at || call.started_at,
  };
}

const RunningToolStepCard: React.FC<{ call: SubagentToolCallRecord }> = ({ call }) => {
  const [expanded, setExpanded] = useState(false);
  const argSummary = summarizeToolArgs(call.arguments);
  const formattedArgs = useMemo(() => {
    if (call.arguments === undefined || call.arguments === null) return null;
    try {
      return JSON.stringify(call.arguments, null, 2);
    } catch {
      return String(call.arguments);
    }
  }, [call.arguments]);

  return (
    <div className="tool-step tool-step-running tool-card">
      <button
        type="button"
        className="tool-step-toggle tool-card-header"
        onClick={() => formattedArgs && setExpanded((prev) => !prev)}
        aria-expanded={expanded}
        disabled={!formattedArgs}
      >
        <span className="tool-step-left">
          <span className="subagent-dot dot-running" aria-hidden="true" />
          <span className="tool-step-name">{call.tool_name}</span>
          {argSummary && (
            <>
              <span className="tool-step-sep" aria-hidden="true">
                ·
              </span>
              <span
                className="muted truncate"
                style={{
                  fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
                  fontSize: "11.5px",
                  maxWidth: "220px",
                }}
                title={argSummary}
              >
                {argSummary}
              </span>
            </>
          )}
          <span className="tool-step-sep" aria-hidden="true">
            ·
          </span>
          <span className="tool-step-summary tool-summary-running">running…</span>
        </span>
        {formattedArgs && (
          <span className="muted" style={{ fontSize: 11, marginLeft: 8 }}>
            {expanded ? "▾" : "▸"}
          </span>
        )}
      </button>
      {expanded && formattedArgs && (
        <div className="tool-step-body tool-card-body">
          <div className="tool-step-section">
            <div className="tool-step-label">Input Arguments</div>
            <pre className="json-preview">{formattedArgs}</pre>
          </div>
        </div>
      )}
    </div>
  );
};

const SubagentToolStepsBatch: React.FC<{
  calls: SubagentToolCallRecord[];
  threadId: string;
  isSubagentRunning: boolean;
}> = ({ calls, threadId, isSubagentRunning }) => {
  const activeTool = useMemo(
    () =>
      calls
        .slice()
        .reverse()
        .find((c) => c.status === "running") ?? null,
    [calls]
  );
  const [open, setOpen] = useState(false);

  const previewNames = useMemo(() => {
    const names: string[] = [];
    for (const c of calls) {
      const clean = c.tool_name.replace(/^tool\./, "");
      if (!names.includes(clean)) names.push(clean);
    }
    return names.length <= 3
      ? names.join(", ")
      : `${names.slice(0, 3).join(", ")} +${names.length - 3}`;
  }, [calls]);

  if (calls.length === 0) return null;

  return (
    <div
      className={`mc-tool-batch ${open ? "is-open" : ""} ${
        activeTool || isSubagentRunning ? "is-running" : ""
      }`}
    >
      <button
        type="button"
        className="mc-tool-batch-head"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
      >
        <span className={`mc-tool-batch-chevron ${open ? "open" : ""}`} aria-hidden="true">
          ▸
        </span>
        {activeTool && <span className="mc-thinking-dot" aria-hidden="true" />}
        <span className="mc-tool-batch-count">
          {activeTool
            ? `Running ${activeTool.tool_name}… (${calls.length} ${
                calls.length === 1 ? "step" : "steps"
              })`
            : `Used ${calls.length} tool ${calls.length === 1 ? "step" : "steps"}`}
        </span>
        <span className="mc-tool-batch-names truncate">{previewNames}</span>
      </button>
      {open && (
        <div className="mc-tool-batch-body">
          {calls.map((tc) =>
            tc.status === "running" ? (
              <RunningToolStepCard key={tc.tool_call_id} call={tc} />
            ) : (
              <ToolStepCard
                key={tc.tool_call_id}
                message={subagentToolToMessage(tc, threadId)}
              />
            )
          )}
        </div>
      )}
    </div>
  );
};

interface SubagentDetailViewProps {
  record: SubagentRunRecord;
  threadTitle?: string;
  liveOutput?: string;
  liveReasoning?: string;
  nowMs: number;
  compact?: boolean;
  onOpenThread?: (threadId: string) => void;
  onExpandFullMonitor?: (subagentId: string) => void;
  onCloseDrawer?: () => void;
}

const SubagentDetailView: React.FC<SubagentDetailViewProps> = ({
  record,
  threadTitle,
  liveOutput,
  liveReasoning,
  nowMs,
  compact = false,
  onOpenThread,
  onExpandFullMonitor,
  onCloseDrawer,
}) => {
  const [copiedOutput, setCopiedOutput] = useState(false);

  const normStatus = normalizeStatus(record.status);
  const duration = effectiveDurationMs(record, nowMs);
  const outputText =
    normStatus === "running" && liveOutput && liveOutput.length > (record.output_text?.length ?? 0)
      ? liveOutput
      : record.output_text || liveOutput || "";
  const reasoningText =
    normStatus === "running" &&
    liveReasoning &&
    liveReasoning.length > (record.reasoning_text?.length ?? 0)
      ? liveReasoning
      : record.reasoning_text || liveReasoning || "";

  const toolCount = Math.max(record.total_tool_calls || 0, record.tool_calls.length);
  const activeTool = useMemo(
    () =>
      record.tool_calls
        .slice()
        .reverse()
        .find((tc) => tc.status === "running") ?? null,
    [record.tool_calls]
  );

  const startedTimeLabel = useMemo(() => {
    const ts = Date.parse(record.started_at);
    if (Number.isNaN(ts)) return "";
    return new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }, [record.started_at]);

  const handleCopyOutput = async () => {
    if (!outputText) return;
    try {
      await navigator.clipboard?.writeText(outputText);
      setCopiedOutput(true);
      window.setTimeout(() => setCopiedOutput(false), 1400);
    } catch {
      // Clipboard unavailable
    }
  };

  return (
    <div className={`subagent-detail ${compact ? "is-compact" : ""}`}>
      <div className="subagent-detail-header">
        <div className="subagent-detail-title-group">
          <div className="subagent-detail-title-row">
            <h3 className="subagent-detail-name">{record.display_name || record.name}</h3>
            <StatusBadge status={record.status} />
          </div>
          {record.description && (
            <p className="subagent-detail-desc">{record.description}</p>
          )}
          <div className="subagent-detail-chips">
            {record.agent_type && (
              <span className="subagent-meta-chip">{record.agent_type}</span>
            )}
            {record.execution_mode && (
              <span className="subagent-meta-chip">{record.execution_mode}</span>
            )}
            {record.model && (
              <span className="subagent-meta-chip chip-model">{record.model}</span>
            )}
            <span className="subagent-meta-chip">{formatDurationMs(duration)}</span>
            <span className="subagent-meta-chip">
              {toolCount} {toolCount === 1 ? "tool" : "tools"}
            </span>
            {typeof (record.usage?.total_tokens ?? record.total_tokens) === "number" && (
              <span
                className="subagent-meta-chip"
                title={
                  record.usage
                    ? `Total: ${formatExactTokens(record.usage.total_tokens)} (${formatCompactNumber(record.usage.input_tokens)} in / ${formatCompactNumber(record.usage.output_tokens)} out${
                        record.usage.cache_read_tokens > 0
                          ? ` · ${formatCompactNumber(record.usage.cache_read_tokens)} cached`
                          : ""
                      }${
                        record.usage.reasoning_tokens > 0
                          ? ` · ${formatCompactNumber(record.usage.reasoning_tokens)} reasoning`
                          : ""
                      })`
                    : undefined
                }
              >
                {formatTokens(record.usage?.total_tokens ?? record.total_tokens)}
              </span>
            )}
            {getCreditBadgeText(record.usage) && (
              <span className="subagent-meta-chip chip-credit">
                {getCreditBadgeText(record.usage)}
              </span>
            )}
          </div>
        </div>

        <div className="subagent-detail-actions">
          {compact && onExpandFullMonitor && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => onExpandFullMonitor(record.id)}
            >
              Full Monitor
            </button>
          )}
          {!compact && onOpenThread && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              title={threadTitle ? `Open parent session: ${threadTitle}` : "Open parent session"}
              onClick={() => onOpenThread(record.thread_id)}
            >
              Open Parent Session
            </button>
          )}
          {compact && onCloseDrawer && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={onCloseDrawer}
            >
              Back
            </button>
          )}
        </div>
      </div>

      {/* Thread-style Conversation Stream */}
      <div className={`unified-thread-stream ${compact ? "is-narrow" : ""}`}>
        {record.prompt && (
          <CollapsiblePromptBubble
            content={record.prompt}
            timestamp={record.started_at}
            collapseThreshold={320}
          />
        )}

        <article
          className={`mc-assistant-turn ${normStatus === "running" ? "msg-streaming" : ""}`}
        >
          <div className="mc-assistant-head">
            <AssistantHexBadge streaming={normStatus === "running"} />
            <span className="mc-assistant-name">{record.display_name || record.name}</span>
            {record.model && (
              <span className="thread-model-pill" title={record.model}>
                {record.model}
              </span>
            )}
            {startedTimeLabel && <span className="mc-turn-time">{startedTimeLabel}</span>}
            {normStatus === "running" && (
              <span className="streaming-label">
                {outputText ? "Streaming" : reasoningText ? "Thinking" : "Running"}
              </span>
            )}
            {outputText && (
              <button
                type="button"
                className="mc-copy-btn"
                title="Copy response markdown"
                onClick={() => void handleCopyOutput()}
              >
                {copiedOutput ? "Copied" : "Copy"}
              </button>
            )}
          </div>

          {reasoningText.trim().length > 0 && (
            <div className="mc-assistant-indent">
              <ThreadThinkingBlock
                content={reasoningText}
                isStreaming={normStatus === "running" && !outputText}
                hasResponseStarted={Boolean(outputText)}
              />
            </div>
          )}

          {record.tool_calls.length > 0 && (
            <div className="mc-assistant-indent">
              <SubagentToolStepsBatch
                calls={record.tool_calls}
                threadId={record.thread_id}
                isSubagentRunning={normStatus === "running"}
              />
            </div>
          )}

          {record.error && (
            <div className="mc-assistant-indent">
              <div className="subagent-error-banner">
                <strong>Subagent Error:</strong> {record.error}
              </div>
            </div>
          )}

          <div className="mc-assistant-body">
            {outputText ? (
              <>
                <MarkdownBody content={outputText} />
                {normStatus === "running" && (
                  <span className="stream-cursor" aria-hidden="true" />
                )}
              </>
            ) : normStatus === "running" ? (
              <div className="thread-working-row">
                <span className="mc-thinking-dot" aria-hidden="true" />
                <span>
                  {activeTool
                    ? `Running ${activeTool.tool_name}…`
                    : "Working — response will stream here…"}
                </span>
              </div>
            ) : !record.error ? (
              <div className="empty-hint">No text output captured.</div>
            ) : null}
          </div>
        </article>
      </div>
    </div>
  );
};

export interface SubagentMonitorProps {
  mode?: "page" | "drawer";
  subagents: SubagentRunRecord[];
  threads: ThreadRecord[];
  activeThreadId: string | null;
  selectedSubagentId: string | null;
  streamingById: Record<string, string>;
  reasoningById: Record<string, string>;
  onSelectSubagent: (id: string | null) => void;
  onOpenThread: (threadId: string) => void;
  onExpandFullMonitor?: (id: string) => void;
  agents?: AgentSummary[];
  availableModels?: string[];
  defaultWorkingDirectory?: string;
  swarmRevision?: number;
  initialView?: "subagents" | "swarm";
  viewNonce?: number;
  selectedSwarmId?: string | null;
  onSwarmsChange?: (swarms: SwarmRecord[]) => void;
  approvals?: ApprovalRecord[];
  onDecideApproval?: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
}

export const SubagentMonitor: React.FC<SubagentMonitorProps> = ({
  mode = "page",
  subagents,
  threads,
  activeThreadId,
  selectedSubagentId,
  streamingById,
  reasoningById,
  onSelectSubagent,
  onOpenThread,
  onExpandFullMonitor,
  agents,
  availableModels,
  defaultWorkingDirectory,
  swarmRevision,
  initialView,
  viewNonce,
  selectedSwarmId,
  onSwarmsChange,
  approvals,
  onDecideApproval,
}) => {
  const [activeView, setActiveView] = useState<"subagents" | "swarm">(
    initialView ?? "swarm"
  );
  const [activeSwarmCount, setActiveSwarmCount] = useState(0);
  const [totalSwarmCount, setTotalSwarmCount] = useState(0);
  const [scope, setScope] = useState<"all" | "session">("all");
  const [statusFilter, setStatusFilter] = useState<"all" | "running" | "completed" | "failed">("all");
  const [search, setSearch] = useState("");

  useEffect(() => {
    if (initialView) {
      setActiveView(initialView);
    } else if (selectedSwarmId) {
      setActiveView("swarm");
    }
  }, [initialView, viewNonce, selectedSwarmId]);

  const handleSwarmsLoaded = useCallback(
    (list: SwarmRecord[]) => {
      setTotalSwarmCount(list.length);
      setActiveSwarmCount(
        list.filter((s) => s.status.toLowerCase() === "active").length
      );
      onSwarmsChange?.(list);
    },
    [onSwarmsChange]
  );

  useEffect(() => {
    if (mode !== "page") return;
    let cancelled = false;
    void jarvisClient
      .listSwarms()
      .then((list) => {
        if (!cancelled) handleSwarmsLoaded(list);
      })
      .catch(() => {
        // Ignore transient fetch errors for the tab indicator
      });
    return () => {
      cancelled = true;
    };
  }, [mode, swarmRevision, handleSwarmsLoaded]);

  const hasAnyRunning = useMemo(
    () => subagents.some((s) => normalizeStatus(s.status) === "running"),
    [subagents]
  );
  const nowMs = useLiveNow(hasAnyRunning);

  const threadTitleById = useMemo(() => {
    const map = new Map<string, string>();
    for (const t of threads) map.set(t.id, t.title);
    return map;
  }, [threads]);

  // Compact drawer mode: inspect a single chosen subagent alongside chat
  if (mode === "drawer") {
    const record = subagents.find((s) => s.id === selectedSubagentId) ?? null;
    if (!record) return null;
    return (
      <section className="panel-section grow subagent-drawer-wrap">
        <SubagentDetailView
          record={record}
          threadTitle={threadTitleById.get(record.thread_id)}
          liveOutput={streamingById[record.id]}
          liveReasoning={reasoningById[record.id]}
          nowMs={nowMs}
          compact
          onOpenThread={onOpenThread}
          onExpandFullMonitor={onExpandFullMonitor}
          onCloseDrawer={() => onSelectSubagent(null)}
        />
      </section>
    );
  }

  const scoped = useMemo(() => {
    if (scope === "session" && activeThreadId) {
      return subagents.filter((s) => s.thread_id === activeThreadId);
    }
    return subagents;
  }, [subagents, scope, activeThreadId]);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return scoped.filter((s) => {
      const norm = normalizeStatus(s.status);
      if (statusFilter !== "all" && norm !== statusFilter) return false;
      if (!q) return true;
      const threadTitle = (threadTitleById.get(s.thread_id) ?? "").toLowerCase();
      return (
        s.display_name.toLowerCase().includes(q) ||
        s.name.toLowerCase().includes(q) ||
        (s.description ?? "").toLowerCase().includes(q) ||
        (s.agent_type ?? "").toLowerCase().includes(q) ||
        (s.model ?? "").toLowerCase().includes(q) ||
        threadTitle.includes(q)
      );
    });
  }, [scoped, statusFilter, search, threadTitleById]);

  const stats = useMemo(() => {
    let running = 0;
    let completed = 0;
    let failed = 0;
    let totalTools = 0;
    let totalTokens = 0;
    let totalAiCredits = 0;
    let hasAiCredits = false;
    let totalPremiumRequests = 0;
    let hasPremiumRequests = false;
    for (const s of scoped) {
      const norm = normalizeStatus(s.status);
      if (norm === "running") running += 1;
      else if (norm === "failed") failed += 1;
      else completed += 1;
      totalTools += Math.max(s.total_tool_calls || 0, s.tool_calls.length);
      const tok = s.usage?.total_tokens ?? s.total_tokens;
      if (typeof tok === "number") totalTokens += tok;
      if (typeof s.usage?.ai_credits === "number") {
        totalAiCredits += s.usage.ai_credits;
        hasAiCredits = true;
      }
      if (
        typeof s.usage?.premium_requests === "number" &&
        (s.usage.has_copilot || s.usage.premium_requests > 0)
      ) {
        totalPremiumRequests += s.usage.premium_requests;
        hasPremiumRequests = true;
      }
    }
    return {
      running,
      completed,
      failed,
      totalTools,
      totalTokens,
      totalAiCredits: hasAiCredits ? totalAiCredits : null,
      totalPremiumRequests: hasPremiumRequests ? totalPremiumRequests : null,
    };
  }, [scoped]);

  const selectedRecord = useMemo(() => {
    if (selectedSubagentId) {
      const exact = filtered.find((s) => s.id === selectedSubagentId);
      if (exact) return exact;
      const anyMatch = subagents.find((s) => s.id === selectedSubagentId);
      if (anyMatch) return anyMatch;
    }
    return filtered[0] ?? null;
  }, [selectedSubagentId, filtered, subagents]);

  return (
    <div className={`subagent-monitor-page ${activeView === "swarm" ? "is-swarm-mode" : ""}`}>
      <div className="subagent-space-header">
        <div
          className="subagent-space-switcher"
          role="tablist"
          aria-label="Swarm and subagents view"
        >
          <button
            type="button"
            role="tab"
            aria-selected={activeView === "swarm"}
            className={`subagent-space-tab ${activeView === "swarm" ? "active" : ""}`}
            onClick={() => setActiveView("swarm")}
          >
            {activeSwarmCount > 0 && (
              <span
                className="subagent-space-live-dot"
                title={`${activeSwarmCount} active swarm${activeSwarmCount === 1 ? "" : "s"}`}
              />
            )}
            <span>Swarm Board</span>
            {totalSwarmCount > 0 && (
              <span className="subagent-space-tab-count">{totalSwarmCount}</span>
            )}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeView === "subagents"}
            className={`subagent-space-tab ${activeView === "subagents" ? "active" : ""}`}
            onClick={() => setActiveView("subagents")}
          >
            {hasAnyRunning && (
              <span
                className="subagent-space-live-dot"
                title="In-turn subagents currently running"
              />
            )}
            <span>In-Turn Subagents</span>
            <span className="subagent-space-tab-count">{subagents.length}</span>
          </button>
        </div>
      </div>

      {activeView === "swarm" ? (
        <Suspense
          fallback={
            <div className="empty-hint" role="status" style={{ padding: "24px" }}>
              Loading swarm board…
            </div>
          }
        >
          <SwarmBoard
            agents={agents ?? []}
            availableModels={availableModels}
            defaultWorkingDirectory={defaultWorkingDirectory}
            swarmRevision={swarmRevision}
            initialSwarmId={selectedSwarmId}
            selectionNonce={viewNonce}
            onOpenThread={onOpenThread}
            onSwarmsLoaded={handleSwarmsLoaded}
            approvals={approvals}
            onDecideApproval={onDecideApproval}
          />
        </Suspense>
      ) : (
        <>
          <div className="subagent-monitor-topbar">
        <div className="subagent-kpi-row">
          <div className={`subagent-kpi ${stats.running > 0 ? "is-running" : ""}`}>
            <span className="subagent-kpi-val">{stats.running}</span>
            <span className="subagent-kpi-label">Running</span>
          </div>
          <div className="subagent-kpi">
            <span className="subagent-kpi-val">{stats.completed}</span>
            <span className="subagent-kpi-label">Completed</span>
          </div>
          <div className={`subagent-kpi ${stats.failed > 0 ? "is-err" : ""}`}>
            <span className="subagent-kpi-val">{stats.failed}</span>
            <span className="subagent-kpi-label">Failed</span>
          </div>
          <div className="subagent-kpi">
            <span className="subagent-kpi-val">{stats.totalTools}</span>
            <span className="subagent-kpi-label">Tool Calls</span>
          </div>
          {stats.totalTokens > 0 && (
            <div className="subagent-kpi">
              <span className="subagent-kpi-val">{formatTokens(stats.totalTokens)}</span>
              <span className="subagent-kpi-label">Tokens</span>
            </div>
          )}
          {stats.totalAiCredits !== null ? (
            <div className="subagent-kpi">
              <span className="subagent-kpi-val">{formatCredits(stats.totalAiCredits)}</span>
              <span className="subagent-kpi-label">AI Credits</span>
            </div>
          ) : stats.totalPremiumRequests !== null ? (
            <div className="subagent-kpi">
              <span className="subagent-kpi-val">
                {formatPremiumRequests(stats.totalPremiumRequests)}
              </span>
              <span className="subagent-kpi-label">Premium Reqs</span>
            </div>
          ) : null}
        </div>

        <div className="subagent-filter-bar">
          <div className="segmented-mini" role="group" aria-label="Subagent scope">
            <button
              type="button"
              className={`seg-btn ${scope === "all" ? "active" : ""}`}
              onClick={() => setScope("all")}
            >
              All Sessions ({subagents.length})
            </button>
            <button
              type="button"
              className={`seg-btn ${scope === "session" ? "active" : ""}`}
              disabled={!activeThreadId}
              onClick={() => setScope("session")}
            >
              Current Session
            </button>
          </div>

          <div className="segmented-mini" role="group" aria-label="Status filter">
            {(["all", "running", "completed", "failed"] as const).map((st) => (
              <button
                key={st}
                type="button"
                className={`seg-btn ${statusFilter === st ? "active" : ""}`}
                onClick={() => setStatusFilter(st)}
              >
                {st === "all"
                  ? "All"
                  : st === "running"
                    ? "Running"
                    : st === "completed"
                      ? "Done"
                      : "Failed"}
              </button>
            ))}
          </div>

          <input
            type="text"
            className="subagent-search-input"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Filter subagents, models, sessions..."
            aria-label="Filter subagents"
          />
        </div>
      </div>

      <div className="subagent-monitor-body">
        <div className="subagent-list-pane">
          {filtered.map((rec) => {
            const norm = normalizeStatus(rec.status);
            const activeTool = rec.tool_calls
              .slice()
              .reverse()
              .find((tc) => tc.status === "running");
            const latestTool = rec.tool_calls[rec.tool_calls.length - 1];
            const isSelected = selectedRecord?.id === rec.id;
            const duration = effectiveDurationMs(rec, nowMs);
            const toolCount = Math.max(rec.total_tool_calls || 0, rec.tool_calls.length);
            const sessionName = threadTitleById.get(rec.thread_id) ?? "Session";

            return (
              <button
                key={rec.id}
                type="button"
                className={`subagent-list-card status-${norm} ${isSelected ? "selected" : ""} ${
                  rec.parent_subagent_id ? "is-nested" : ""
                }`}
                onClick={() => onSelectSubagent(rec.id)}
              >
                <div className="subagent-list-card-top">
                  <span className={`subagent-dot dot-${norm}`} />
                  <span className="subagent-list-name truncate">
                    {rec.display_name || rec.name}
                  </span>
                  <span className="subagent-list-duration">{formatDurationMs(duration)}</span>
                </div>

                {rec.description && (
                  <div className="subagent-list-desc truncate">{rec.description}</div>
                )}

                <div className="subagent-list-meta">
                  <span className="truncate">{sessionName}</span>
                  <span>·</span>
                  <span>
                    {toolCount} {toolCount === 1 ? "tool" : "tools"}
                  </span>
                  {rec.model && (
                    <>
                      <span>·</span>
                      <span className="truncate">{rec.model}</span>
                    </>
                  )}
                  {typeof (rec.usage?.total_tokens ?? rec.total_tokens) === "number" && (
                    <>
                      <span>·</span>
                      <span className="usage-inline-stat">
                        {formatTokens(rec.usage?.total_tokens ?? rec.total_tokens)}
                        {getCreditBadgeText(rec.usage)
                          ? ` · ${getCreditBadgeText(rec.usage)}`
                          : ""}
                      </span>
                    </>
                  )}
                </div>

                {(activeTool || latestTool) && (
                  <div className="subagent-list-activity truncate">
                    {activeTool
                      ? `Running ${activeTool.tool_name}…`
                      : `Last tool: ${latestTool.tool_name}`}
                  </div>
                )}
              </button>
            );
          })}

          {filtered.length === 0 && (
            <div className="subagent-empty-state">
              <div className="subagent-empty-title">No subagents yet</div>
              <p className="muted">
                Ask Jarvis to delegate or spin up parallel subagents in any session — they will
                appear here live with their tool timeline, thinking, and streamed output.
              </p>
            </div>
          )}
        </div>

        <div className="subagent-detail-pane">
          {selectedRecord ? (
            <SubagentDetailView
              record={selectedRecord}
              threadTitle={threadTitleById.get(selectedRecord.thread_id)}
              liveOutput={streamingById[selectedRecord.id]}
              liveReasoning={reasoningById[selectedRecord.id]}
              nowMs={nowMs}
              onOpenThread={onOpenThread}
            />
          ) : (
            <div className="subagent-empty-state">
              <div className="subagent-empty-title">Select a subagent to inspect</div>
              <p className="muted">
                Click any subagent on the left to inspect its prompt, live tool calls, reasoning,
                and response.
              </p>
            </div>
          )}
            </div>
          </div>
        </>
      )}
    </div>
  );
};

interface InlineSubagentStripProps {
  subagents: SubagentRunRecord[];
  onInspectSubagent: (id: string) => void;
  onOpenFullMonitor: () => void;
}

export const InlineSubagentStrip: React.FC<InlineSubagentStripProps> = ({
  subagents,
  onInspectSubagent,
  onOpenFullMonitor,
}) => {
  const [collapsed, setCollapsed] = useState(false);
  const runningCount = useMemo(
    () => subagents.filter((s) => normalizeStatus(s.status) === "running").length,
    [subagents]
  );
  const nowMs = useLiveNow(runningCount > 0);

  if (subagents.length === 0) return null;

  return (
    <div className={`inline-subagent-strip ${runningCount > 0 ? "has-running" : ""}`}>
      <div className="inline-subagent-header">
        <button
          type="button"
          className="inline-subagent-toggle"
          onClick={() => setCollapsed((v) => !v)}
        >
          <span className={`subagent-dot ${runningCount > 0 ? "dot-running" : "dot-completed"}`} />
          <span className="inline-subagent-title">
            Subagents ({subagents.length})
            {runningCount > 0 ? ` · ${runningCount} running` : ""}
          </span>
          <span className="inline-subagent-caret">{collapsed ? "▸" : "▾"}</span>
        </button>

        <button
          type="button"
          className="btn-ghost btn-xs"
          onClick={onOpenFullMonitor}
        >
          Monitor All
        </button>
      </div>

      {!collapsed && (
        <div className="inline-subagent-grid">
          {subagents.slice(0, 8).map((rec) => {
            const norm = normalizeStatus(rec.status);
            const activeTool = rec.tool_calls
              .slice()
              .reverse()
              .find((tc) => tc.status === "running");
            const duration = effectiveDurationMs(rec, nowMs);
            const toolCount = Math.max(rec.total_tool_calls || 0, rec.tool_calls.length);

            return (
              <button
                key={rec.id}
                type="button"
                className={`inline-subagent-card status-${norm}`}
                onClick={() => onInspectSubagent(rec.id)}
                title="Click to inspect subagent live activity and output"
              >
                <div className="inline-subagent-card-top">
                  <span className={`subagent-dot dot-${norm}`} />
                  <span className="inline-subagent-card-name truncate">
                    {rec.display_name || rec.name}
                  </span>
                  <span className="inline-subagent-card-time">
                    {formatDurationMs(duration)}
                  </span>
                </div>
                <div className="inline-subagent-card-sub truncate">
                  {activeTool
                    ? `Running ${activeTool.tool_name}…`
                    : rec.description || `${toolCount} tool calls`}
                </div>
                <div className="inline-subagent-card-foot">
                  {rec.agent_type && <span>{rec.agent_type}</span>}
                  <span>
                    {toolCount} {toolCount === 1 ? "tool" : "tools"}
                  </span>
                  {typeof (rec.usage?.total_tokens ?? rec.total_tokens) === "number" && (
                    <span>
                      {formatTokens(rec.usage?.total_tokens ?? rec.total_tokens)}
                      {getCreditBadgeText(rec.usage)
                        ? ` · ${getCreditBadgeText(rec.usage)}`
                        : ""}
                    </span>
                  )}
                  <span className="inline-subagent-inspect-cta">Inspect →</span>
                </div>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
};
