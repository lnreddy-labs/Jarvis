import React, { useEffect, useMemo, useRef, useState } from "react";
import { cleanReasoningForDisplay } from "../../lib/reasoning";
import type { MessageRecord } from "../../types/jarvis";
import { MarkdownBody } from "../MarkdownBody";
import { ToolStepCard } from "../ToolStepCard";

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

export const WorkerToolBatch: React.FC<{ tools: MessageRecord[] }> = ({ tools }) => {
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

export const RefreshIcon: React.FC<{ spinning?: boolean }> = ({ spinning = false }) => (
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

export const TrashIcon: React.FC = () => (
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

export const FolderIcon: React.FC = () => (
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

export const GitDiffIcon: React.FC = () => (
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
