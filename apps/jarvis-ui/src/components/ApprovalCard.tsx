import React, { useMemo, useState } from "react";
import type { ApprovalDecisionPayload } from "../lib/client";
import type { ApprovalRecord } from "../types/jarvis";

interface ApprovalCardProps {
  item: ApprovalRecord;
  variant?: "inline" | "compact";
  onDecide: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onJumpToThread?: (threadId: string) => void;
}

interface ArgSummaryEntry {
  key: string;
  value: string;
}

const MAX_SUMMARY_FIELDS = 6;

function formatHumanValue(value: unknown): string {
  if (value === null) return "null";
  if (value === undefined) return "—";
  if (typeof value === "string") {
    const clean = value.replace(/\s+/g, " ").trim();
    if (!clean) return '""';
    return clean.length > 140 ? `${clean.slice(0, 139)}…` : clean;
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  if (Array.isArray(value)) {
    if (value.length === 0) return "[]";
    const primitivePreview = value
      .slice(0, 3)
      .every((v) => typeof v === "string" || typeof v === "number" || typeof v === "boolean");
    if (primitivePreview) {
      const joined = value.slice(0, 3).map(String).join(", ");
      const suffix = value.length > 3 ? ` (+${value.length - 3})` : "";
      const text = `${joined}${suffix}`;
      return text.length > 120 ? `${text.slice(0, 119)}…` : text;
    }
    return `[${value.length} item${value.length === 1 ? "" : "s"}]`;
  }
  if (typeof value === "object") {
    const keys = Object.keys(value as Record<string, unknown>);
    if (keys.length === 0) return "{}";
    const preview = keys.slice(0, 3).join(", ");
    const more = keys.length > 3 ? `, +${keys.length - 3}` : "";
    return `{ ${preview}${more} }`;
  }
  return String(value);
}

function summarizeArgs(toolArgs: unknown): { entries: ArgSummaryEntry[]; hiddenCount: number } {
  if (!toolArgs || typeof toolArgs !== "object" || Array.isArray(toolArgs)) {
    if (toolArgs === null || toolArgs === undefined) {
      return { entries: [], hiddenCount: 0 };
    }
    return {
      entries: [{ key: "input", value: formatHumanValue(toolArgs) }],
      hiddenCount: 0,
    };
  }
  const pairs = Object.entries(toolArgs as Record<string, unknown>);
  const visible = pairs.slice(0, MAX_SUMMARY_FIELDS).map(([key, val]) => ({
    key,
    value: formatHumanValue(val),
  }));
  return {
    entries: visible,
    hiddenCount: Math.max(0, pairs.length - visible.length),
  };
}

const ShieldAlertIcon: React.FC = () => (
  <svg
    width="14"
    height="14"
    viewBox="0 0 16 16"
    fill="none"
    aria-hidden="true"
    style={{ flexShrink: 0, color: "var(--warn)" }}
  >
    <path
      d="M8 1.6L13.5 3.7V7.6C13.5 11.05 11.15 13.75 8 14.6C4.85 13.75 2.5 11.05 2.5 7.6V3.7L8 1.6Z"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinejoin="round"
    />
    <path
      d="M8 5.2V8.5M8 10.8H8.01"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
    />
  </svg>
);

export const ApprovalCard: React.FC<ApprovalCardProps> = ({
  item,
  variant = "compact",
  onDecide,
  onJumpToThread,
}) => {
  const [jsonExpanded, setJsonExpanded] = useState(false);
  const [editing, setEditing] = useState(false);
  const [draftJson, setDraftJson] = useState("");
  const [jsonError, setJsonError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const prettyJson = useMemo(() => {
    try {
      return JSON.stringify(item.tool_args, null, 2);
    } catch {
      return String(item.tool_args);
    }
  }, [item.tool_args]);

  const { entries: argEntries, hiddenCount } = useMemo(
    () => summarizeArgs(item.tool_args),
    [item.tool_args]
  );

  const openEditor = () => {
    setDraftJson(prettyJson);
    setJsonError(null);
    setJsonExpanded(true);
    setEditing(true);
  };

  const cancelEditor = () => {
    setEditing(false);
    setJsonError(null);
  };

  const toggleRawJson = () => {
    if (jsonExpanded) {
      setJsonExpanded(false);
      setEditing(false);
      setJsonError(null);
    } else {
      setJsonExpanded(true);
    }
  };

  const isNativeSdkApproval = useMemo(() => {
    if (!item.tool_args || typeof item.tool_args !== "object" || Array.isArray(item.tool_args)) {
      return false;
    }
    const obj = item.tool_args as Record<string, unknown>;
    return typeof obj.toolCallId === "string" || typeof obj.kind === "string";
  }, [item.tool_args]);

  const handleDecision = async (approved: boolean, scope: "once" | "session" = "once") => {
    setJsonError(null);
    let editedArgs: Record<string, unknown> | undefined;

    if (approved && editing && !isNativeSdkApproval) {
      try {
        const parsed = JSON.parse(draftJson) as unknown;
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
          setJsonError("Tool arguments must be a JSON object.");
          return;
        }
        editedArgs = parsed as Record<string, unknown>;
      } catch (err) {
        setJsonError(err instanceof Error ? err.message : "Invalid JSON");
        return;
      }
    }

    setBusy(true);
    try {
      await onDecide(item.id, {
        approved,
        scope: approved ? scope : "once",
        edited_args: editedArgs,
        grant_rule: approved && scope === "session" ? { scope: "session" } : { scope: "once" },
      });
      setEditing(false);
      setJsonExpanded(false);
    } finally {
      setBusy(false);
    }
  };

  const handleEditorKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if ((e.metaKey || e.ctrlKey) && e.key === "Enter" && !busy) {
      e.preventDefault();
      void handleDecision(true, "once");
    } else if (e.key === "Escape") {
      e.preventDefault();
      cancelEditor();
    }
  };

  const isBubbled = Boolean(item.parent_thread_id && item.parent_thread_id !== item.thread_id);

  return (
    <div
      className={`approval-card ${variant === "inline" ? "approval-card-inline" : ""}`}
      role="region"
      aria-label={`Approval required for ${item.tool_name}`}
      style={{ borderLeft: "3px solid var(--warn)" }}
    >
      <div className="approval-header">
        <div className="inline-actions" style={{ gap: "7px", flexWrap: "wrap", minWidth: 0 }}>
          <ShieldAlertIcon />
          <span className="approval-kicker">
            {isBubbled ? "SUB-AGENT APPROVAL" : "APPROVAL REQUIRED"}
          </span>
          <span
            className="tool-tag"
            style={{
              background: "var(--warn-soft)",
              padding: "1px 6px",
              borderRadius: "4px",
              border: "1px solid rgba(245, 158, 11, 0.28)",
              fontWeight: 600,
            }}
          >
            {item.tool_name}
          </span>
          {isBubbled && <span className="approval-delegated-via">via {item.agent_id}</span>}
        </div>

        <div className="inline-actions" style={{ flexShrink: 0 }}>
          {onJumpToThread && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => onJumpToThread(item.thread_id)}
              title={`Open ${item.agent_id} thread`}
            >
              {item.agent_id} ↗
            </button>
          )}
          {!onJumpToThread && !isBubbled && <span className="muted">{item.agent_id}</span>}
          <button
            type="button"
            className="btn-ghost btn-xs"
            onClick={toggleRawJson}
            aria-expanded={jsonExpanded}
          >
            {jsonExpanded ? "Hide JSON" : "JSON"}
          </button>
          {!editing && !isNativeSdkApproval && (
            <button type="button" className="btn-ghost btn-xs" onClick={openEditor}>
              Edit Args
            </button>
          )}
        </div>
      </div>

      {item.reason && <p className="approval-reason">{item.reason}</p>}

      {!editing && (
        <div
          style={{
            marginTop: "6px",
            padding: "7px 10px",
            borderRadius: "6px",
            background: "var(--bg-0)",
            border: "1px solid var(--border)",
            display: "flex",
            flexDirection: "column",
            gap: "4px",
          }}
        >
          {argEntries.length === 0 ? (
            <span className="muted">No arguments</span>
          ) : (
            argEntries.map((entry) => (
              <div
                key={entry.key}
                style={{
                  display: "grid",
                  gridTemplateColumns: "minmax(84px, auto) 1fr",
                  gap: "10px",
                  alignItems: "baseline",
                  fontSize: "12px",
                  lineHeight: 1.4,
                }}
              >
                <span
                  className="muted truncate"
                  style={{
                    fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
                    fontSize: "11px",
                    maxWidth: "150px",
                  }}
                  title={entry.key}
                >
                  {entry.key}
                </span>
                <span
                  style={{
                    color: "var(--text-0)",
                    wordBreak: "break-word",
                    fontSize: "12px",
                  }}
                >
                  {entry.value}
                </span>
              </div>
            ))
          )}
          {hiddenCount > 0 && !jsonExpanded && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => setJsonExpanded(true)}
              style={{ alignSelf: "flex-start", padding: "2px 0", fontSize: "11px" }}
            >
              +{hiddenCount} more field{hiddenCount === 1 ? "" : "s"} · view raw JSON
            </button>
          )}
        </div>
      )}

      {jsonExpanded && (
        <div style={{ marginTop: "8px" }}>
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: "8px",
              marginBottom: "4px",
            }}
          >
            <span className="tool-step-label" style={{ marginBottom: 0 }}>
              {editing ? "Edit Raw Arguments (JSON)" : "Raw Arguments (JSON)"}
            </span>
            {editing ? (
              <div className="inline-actions" style={{ gap: "8px" }}>
                <span className="muted" style={{ fontSize: "10.5px" }}>
                  Ctrl/⌘+Enter to save
                </span>
                <button type="button" className="btn-ghost btn-xs" onClick={cancelEditor}>
                  Cancel Edit
                </button>
              </div>
            ) : !isNativeSdkApproval ? (
              <button type="button" className="btn-ghost btn-xs" onClick={openEditor}>
                Edit JSON
              </button>
            ) : null}
          </div>

          {editing ? (
            <>
              <textarea
                className="approval-json-editor"
                value={draftJson}
                onChange={(e) => setDraftJson(e.target.value)}
                onKeyDown={handleEditorKeyDown}
                spellCheck={false}
                aria-label="Edit tool arguments JSON"
              />
              {jsonError && <div className="error-inline">{jsonError}</div>}
            </>
          ) : (
            <pre className="json-preview">{prettyJson}</pre>
          )}
        </div>
      )}

      <div className="btn-row" style={{ alignItems: "center" }}>
        <button
          type="button"
          className="btn-approve"
          disabled={busy}
          onClick={() => void handleDecision(true, "once")}
        >
          {busy ? "Executing..." : editing ? "Save & Approve" : "Approve Once"}
        </button>
        <button
          type="button"
          className="btn-secondary"
          disabled={busy}
          onClick={() => void handleDecision(true, "session")}
          title="Approve and remember natively in this Copilot SDK session"
        >
          Approve for Session
        </button>
        <button
          type="button"
          className="btn-reject"
          disabled={busy}
          onClick={() => void handleDecision(false, "once")}
          style={variant === "inline" ? { marginLeft: "auto" } : undefined}
        >
          Reject
        </button>
      </div>
    </div>
  );
};
