import React, { useMemo, useState } from "react";
import type { ImageAttachment, MessageRecord } from "../types/jarvis";

interface ToolStepCardProps {
  message: MessageRecord;
  onPreviewImage?: (attachment: ImageAttachment) => void;
  compact?: boolean;
}

export type ToolOutcomeStatus = "ok" | "err" | "dry";

const PRIMARY_ARG_KEYS = [
  "url",
  "path",
  "file_path",
  "file",
  "query",
  "q",
  "command",
  "cmd",
  "to_agent",
  "agent",
  "agent_id",
  "key",
  "topic",
  "selector",
  "title",
  "to",
  "recipient",
  "task",
  "action",
  "name",
  "prompt",
] as const;

function truncateInline(value: string, maxLen = 48): string {
  const singleLine = value.replace(/\s+/g, " ").trim();
  if (singleLine.length <= maxLen) return singleLine;
  return `${singleLine.slice(0, maxLen - 1)}…`;
}

export function extractPrimaryArgPreview(toolArgs: unknown): string | null {
  if (!toolArgs || typeof toolArgs !== "object" || Array.isArray(toolArgs)) {
    if (typeof toolArgs === "string" && toolArgs.trim()) {
      return truncateInline(toolArgs);
    }
    return null;
  }

  const record = toolArgs as Record<string, unknown>;
  for (const key of PRIMARY_ARG_KEYS) {
    const val = record[key];
    if (typeof val === "string" && val.trim()) {
      return truncateInline(val);
    }
    if (typeof val === "number" || typeof val === "boolean") {
      return `${key}=${String(val)}`;
    }
  }

  for (const [key, val] of Object.entries(record)) {
    if (typeof val === "string" && val.trim()) {
      return truncateInline(val);
    }
    if (typeof val === "number" || typeof val === "boolean") {
      return `${key}=${String(val)}`;
    }
  }

  return null;
}

function formatJsonOutput(content: string): string {
  const trimmed = content.trim();
  if (!trimmed) return "";
  if (
    (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
    (trimmed.startsWith("[") && trimmed.endsWith("]"))
  ) {
    try {
      return JSON.stringify(JSON.parse(trimmed), null, 2);
    } catch {
      return content;
    }
  }
  return content;
}

export function summarizeToolOutcome(content: string): { status: ToolOutcomeStatus; summary: string } {
  const lower = content.toLowerCase();
  if (lower.includes('"dry_run": true') || lower.includes("[dry-run]")) {
    return { status: "dry", summary: "dry-run simulated" };
  }
  if (lower.includes("did not submit")) {
    return { status: "err", summary: "not submitted (no live browser)" };
  }
  try {
    const parsed = JSON.parse(content) as {
      ok?: boolean;
      error?: string;
      summary?: string;
      result?: Record<string, unknown>;
    };
    if (parsed.ok === false || parsed.error) {
      return {
        status: "err",
        summary: parsed.error ? truncateInline(String(parsed.error), 72) : "failed",
      };
    }
    if (typeof parsed.summary === "string" && parsed.summary.trim()) {
      return {
        status: "ok",
        summary: truncateInline(parsed.summary, 76),
      };
    }
    if (parsed.result && typeof parsed.result === "object") {
      if ("delegated_to" in parsed.result) {
        const target = String(parsed.result.agent_name ?? parsed.result.delegated_to);
        const st = String(parsed.result.status ?? "completed");
        return {
          status: st === "failed" ? "err" : st === "waiting_approval" ? "dry" : "ok",
          summary: `delegated → ${target} (${st})`,
        };
      }
      if ("specialists" in parsed.result && Array.isArray(parsed.result.specialists)) {
        return {
          status: "ok",
          summary: `${parsed.result.specialists.length} specialists available`,
        };
      }
      if ("submitted" in parsed.result && parsed.result.submitted === false) {
        return { status: "err", summary: "not submitted (no live browser)" };
      }
      if ("captured" in parsed.result) {
        return parsed.result.captured
          ? { status: "ok", summary: "screenshot captured" }
          : { status: "dry", summary: "screenshot unavailable (no live browser)" };
      }
      if ("chained_agents" in parsed.result && Array.isArray(parsed.result.chained_agents)) {
        const chained = parsed.result.chained_agents as string[];
        return {
          status: "ok",
          summary: chained.length > 0 ? `chained → ${chained.join(", ")}` : "event published",
        };
      }
      if ("count" in parsed.result && typeof parsed.result.count === "number") {
        return { status: "ok", summary: `${parsed.result.count} memory matches` };
      }
      if ("saved" in parsed.result && parsed.result.saved) {
        return { status: "ok", summary: `saved ${String(parsed.result.key ?? "memory")}` };
      }
      if ("results" in parsed.result && Array.isArray(parsed.result.results)) {
        return { status: "ok", summary: `${parsed.result.results.length} results` };
      }
      if ("status" in parsed.result) {
        return { status: "ok", summary: truncateInline(String(parsed.result.status), 56) };
      }
    }
    return { status: "ok", summary: "completed" };
  } catch {
    if (lower.includes("failed:")) return { status: "err", summary: "failed" };
    if (lower.includes("executed successfully")) {
      return { status: "ok", summary: "approved & executed" };
    }
    return { status: "ok", summary: "completed" };
  }
}

const StatusIcon: React.FC<{ status: ToolOutcomeStatus }> = ({ status }) => {
  if (status === "ok") {
    return (
      <svg
        width="13"
        height="13"
        viewBox="0 0 16 16"
        fill="none"
        aria-hidden="true"
        style={{ flexShrink: 0, color: "var(--ok)" }}
      >
        <circle cx="8" cy="8" r="6.5" stroke="currentColor" strokeWidth="1.4" strokeOpacity="0.45" />
        <path
          d="M5.2 8.2L7.1 10.1L10.9 6.1"
          stroke="currentColor"
          strokeWidth="1.6"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    );
  }
  if (status === "err") {
    return (
      <svg
        width="13"
        height="13"
        viewBox="0 0 16 16"
        fill="none"
        aria-hidden="true"
        style={{ flexShrink: 0, color: "var(--err)" }}
      >
        <circle cx="8" cy="8" r="6.5" stroke="currentColor" strokeWidth="1.4" strokeOpacity="0.5" />
        <path
          d="M5.75 5.75L10.25 10.25M10.25 5.75L5.75 10.25"
          stroke="currentColor"
          strokeWidth="1.6"
          strokeLinecap="round"
        />
      </svg>
    );
  }
  return (
    <svg
      width="13"
      height="13"
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
      style={{ flexShrink: 0, color: "var(--accent)" }}
    >
      <circle cx="8" cy="8" r="6.5" stroke="currentColor" strokeWidth="1.4" strokeOpacity="0.5" />
      <path
        d="M8 5.2V8.4M8 10.7H8.01"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
      />
    </svg>
  );
};

const ChevronIcon: React.FC<{ expanded: boolean }> = ({ expanded }) => (
  <svg
    width="12"
    height="12"
    viewBox="0 0 16 16"
    fill="none"
    aria-hidden="true"
    className="tool-chevron"
    style={{
      flexShrink: 0,
      width: 12,
      height: 12,
      transform: expanded ? "rotate(90deg)" : "rotate(0deg)",
      transition: "transform 0.14s ease",
    }}
  >
    <path
      d="M6 3.75L10.25 8L6 12.25"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
  </svg>
);

export const ToolStepCard: React.FC<ToolStepCardProps> = ({
  message,
  onPreviewImage,
  compact = false,
}) => {
  const [expanded, setExpanded] = useState(false);
  const [copiedField, setCopiedField] = useState<"args" | "output" | null>(null);

  const outcome = useMemo(() => summarizeToolOutcome(message.content), [message.content]);
  const argPreview = useMemo(
    () => extractPrimaryArgPreview(message.tool_args),
    [message.tool_args]
  );
  const formattedArgs = useMemo(() => {
    if (message.tool_args === undefined || message.tool_args === null) return null;
    try {
      return JSON.stringify(message.tool_args, null, 2);
    } catch {
      return String(message.tool_args);
    }
  }, [message.tool_args]);
  const formattedOutput = useMemo(
    () => (expanded ? formatJsonOutput(message.content) : ""),
    [expanded, message.content]
  );

  const attachments = message.attachments ?? [];
  const timeLabel = useMemo(() => {
    const dt = new Date(message.created_at);
    return Number.isNaN(dt.getTime())
      ? ""
      : dt.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  }, [message.created_at]);

  const handleCopy = async (field: "args" | "output", text: string) => {
    try {
      await navigator.clipboard?.writeText(text);
      setCopiedField(field);
      window.setTimeout(() => {
        setCopiedField((prev) => (prev === field ? null : prev));
      }, 1400);
    } catch {
      // Clipboard unavailable in restricted contexts
    }
  };

  return (
    <div
      className={`tool-step tool-step-${outcome.status} tool-card${
        compact ? " tool-step-compact" : ""
      }`}
    >
      <button
        type="button"
        className="tool-step-toggle tool-card-header"
        onClick={() => setExpanded((prev) => !prev)}
        aria-expanded={expanded}
      >
        <span className="tool-step-left">
          <StatusIcon status={outcome.status} />
          <span className="tool-step-name">{message.tool_name ?? "tool_exec"}</span>
          {argPreview && (
            <>
              <span className="tool-step-sep" aria-hidden="true">
                ·
              </span>
              <span
                className="muted truncate"
                style={{
                  fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
                  fontSize: "11.5px",
                  maxWidth: "240px",
                }}
                title={argPreview}
              >
                {argPreview}
              </span>
            </>
          )}
          <span className="tool-step-sep" aria-hidden="true">
            ·
          </span>
          <span className={`tool-step-summary tool-summary-${outcome.status}`}>
            {outcome.summary}
          </span>
        </span>

        <span
          className="inline-actions"
          style={{ flexShrink: 0, gap: "8px", marginLeft: "8px" }}
        >
          {attachments.length > 0 && (
            <span
              className="muted"
              style={{
                fontSize: "10.5px",
                padding: "1px 5px",
                borderRadius: "4px",
                border: "1px solid var(--border)",
                background: "var(--bg-0)",
              }}
            >
              {attachments.length} img
            </span>
          )}
          {timeLabel && (
            <span
              className="muted"
              style={{ fontVariantNumeric: "tabular-nums", fontSize: "11px" }}
            >
              {timeLabel}
            </span>
          )}
          <ChevronIcon expanded={expanded} />
        </span>
      </button>

      {attachments.length > 0 && (
        <div className="tool-step-attachments">
          {attachments.map((att) => (
            <button
              key={att.id}
              type="button"
              className="attachment-thumb-btn"
              title="Click to inspect screenshot"
              onClick={() => onPreviewImage?.(att)}
            >
              <img
                src={att.data_url}
                alt={att.label || "Captured browser screenshot"}
                className="attachment-thumb-img"
              />
              <span className="attachment-thumb-caption">
                {att.label || "Browser screenshot"}
              </span>
            </button>
          ))}
        </div>
      )}

      {expanded && (
        <div className="tool-step-body tool-card-body">
          {formattedArgs !== null && (
            <div className="tool-step-section">
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: "8px",
                }}
              >
                <div className="tool-step-label" style={{ marginBottom: 0 }}>
                  Input Arguments
                </div>
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  onClick={() => void handleCopy("args", formattedArgs)}
                  style={{ fontSize: "10.5px", padding: "2px 6px" }}
                >
                  {copiedField === "args" ? "Copied" : "Copy"}
                </button>
              </div>
              <pre className="json-preview">{formattedArgs}</pre>
            </div>
          )}

          <div className="tool-step-section">
            <div
              style={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                gap: "8px",
              }}
            >
              <div className="tool-step-label" style={{ marginBottom: 0 }}>
                Output
              </div>
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => void handleCopy("output", formattedOutput)}
                style={{ fontSize: "10.5px", padding: "2px 6px" }}
              >
                {copiedField === "output" ? "Copied" : "Copy"}
              </button>
            </div>
            <pre className="json-preview">{formattedOutput || "(empty output)"}</pre>
          </div>
        </div>
      )}
    </div>
  );
};
