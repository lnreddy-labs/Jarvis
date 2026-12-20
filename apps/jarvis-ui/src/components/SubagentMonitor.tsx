import React, { useEffect, useMemo, useState } from "react";
import type {
  SubagentRunRecord,
  SubagentToolCallRecord,
  ThreadRecord,
} from "../types/jarvis";
import {
  formatCompactNumber,
  formatCredits,
  formatExactTokens,
  formatPremiumRequests,
  formatTokens as formatUsageTokens,
  getCreditBadgeText,
} from "../lib/usage";
import { MarkdownBody } from "./MarkdownBody";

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

const ToolCallRow: React.FC<{ call: SubagentToolCallRecord }> = ({ call }) => {
  const [expanded, setExpanded] = useState(false);
  const norm = call.status === "failed" ? "failed" : call.status === "running" ? "running" : "completed";
  const argSummary = summarizeToolArgs(call.arguments);
  const hasDetails =
    Boolean(call.result_preview) ||
    Boolean(call.error) ||
    (call.arguments !== null &&
      call.arguments !== undefined &&
      typeof call.arguments === "object" &&
      Object.keys(call.arguments as Record<string, unknown>).length > 0);

  let durationLabel: string | null = null;
  if (call.finished_at) {
    const s = Date.parse(call.started_at);
    const e = Date.parse(call.finished_at);
    if (!Number.isNaN(s) && !Number.isNaN(e)) {
      durationLabel = formatDurationMs(Math.max(0, e - s));
    }
  }

  return (
    <div className={`subagent-tool-row status-${norm}`}>
      <button
        type="button"
        className="subagent-tool-row-head"
        disabled={!hasDetails}
        onClick={() => hasDetails && setExpanded((prev) => !prev)}
      >
        <span className={`subagent-dot dot-${norm}`} />
        <span className="subagent-tool-name">{call.tool_name}</span>
        {argSummary && <span className="subagent-tool-summary truncate">{argSummary}</span>}
        <span className="subagent-tool-meta">
          {durationLabel && <span>{durationLabel}</span>}
          {hasDetails && <span className="subagent-tool-caret">{expanded ? "▾" : "▸"}</span>}
        </span>
      </button>

      {expanded && (
        <div className="subagent-tool-detail">
          {call.arguments !== null && call.arguments !== undefined && (
            <div className="subagent-code-block">
              <div className="subagent-code-label">Arguments</div>
              <pre>{JSON.stringify(call.arguments, null, 2)}</pre>
            </div>
          )}
          {call.error && (
            <div className="subagent-code-block is-error">
              <div className="subagent-code-label">Error</div>
              <pre>{call.error}</pre>
            </div>
          )}
          {call.result_preview && (
            <div className="subagent-code-block">
              <div className="subagent-code-label">Result Preview</div>
              <pre>{call.result_preview}</pre>
            </div>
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
  const [promptExpanded, setPromptExpanded] = useState(false);
  const [reasoningExpanded, setReasoningExpanded] = useState(false);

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
            <span className="subagent-meta-chip">
              {formatDurationMs(duration)}
            </span>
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
            {record.usage && record.usage.input_tokens + record.usage.output_tokens > 0 && (
              <span className="subagent-meta-chip">
                {formatCompactNumber(record.usage.input_tokens)} in ·{" "}
                {formatCompactNumber(record.usage.output_tokens)} out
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
              title={threadTitle ? `Open session: ${threadTitle}` : "Open parent session"}
              onClick={() => onOpenThread(record.thread_id)}
            >
              Open Session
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

      {record.error && (
        <div className="subagent-error-banner">
          <strong>Subagent Error:</strong> {record.error}
        </div>
      )}

      {record.prompt && (
        <div className="subagent-section">
          <div className="subagent-section-head">
            <span className="section-label" style={{ marginBottom: 0 }}>
              ASSIGNED PROMPT
            </span>
            {record.prompt.length > 220 && (
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => setPromptExpanded((v) => !v)}
              >
                {promptExpanded ? "Collapse" : "Expand"}
              </button>
            )}
          </div>
          <div className="subagent-prompt-box">
            {promptExpanded || record.prompt.length <= 220
              ? record.prompt
              : `${record.prompt.slice(0, 220)}…`}
          </div>
        </div>
      )}

      <div className="subagent-section">
        <div className="subagent-section-head">
          <span className="section-label" style={{ marginBottom: 0 }}>
            TOOL EXECUTION TIMELINE ({record.tool_calls.length})
          </span>
        </div>
        {record.tool_calls.length > 0 ? (
          <div className="subagent-tool-list">
            {record.tool_calls.map((tc) => (
              <ToolCallRow key={tc.tool_call_id} call={tc} />
            ))}
          </div>
        ) : (
          <div className="empty-hint">
            {normStatus === "running"
              ? "Waiting for subagent tool calls…"
              : "No tool calls recorded for this subagent."}
          </div>
        )}
      </div>

      {reasoningText && (
        <div className="subagent-section">
          <button
            type="button"
            className="subagent-section-toggle"
            onClick={() => setReasoningExpanded((v) => !v)}
          >
            <span className="section-label" style={{ marginBottom: 0 }}>
              THINKING / REASONING {normStatus === "running" ? "· LIVE" : ""}
            </span>
            <span>{reasoningExpanded ? "▾" : "▸"}</span>
          </button>
          {reasoningExpanded && (
            <pre className="subagent-reasoning-pre">{reasoningText}</pre>
          )}
        </div>
      )}

      <div className="subagent-section grow">
        <div className="subagent-section-head">
          <span className="section-label" style={{ marginBottom: 0 }}>
            OUTPUT {normStatus === "running" ? "· STREAMING" : ""}
          </span>
          <span className="muted" style={{ fontSize: 11 }}>
            Started {new Date(record.started_at).toLocaleTimeString()}
          </span>
        </div>
        {outputText ? (
          <div className="subagent-output-card">
            <MarkdownBody content={outputText} />
            {normStatus === "running" && <span className="stream-cursor" aria-hidden="true" />}
          </div>
        ) : (
          <div className="empty-hint">
            {normStatus === "running"
              ? "Subagent is working — output will stream here as soon as it responds…"
              : "No text output captured."}
          </div>
        )}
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
}) => {
  const [scope, setScope] = useState<"all" | "session">("all");
  const [statusFilter, setStatusFilter] = useState<"all" | "running" | "completed" | "failed">("all");
  const [search, setSearch] = useState("");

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
    <div className="subagent-monitor-page">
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
