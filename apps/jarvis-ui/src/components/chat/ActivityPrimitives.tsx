import React, { useEffect, useMemo, useRef, useState } from "react";
import { isImageAttachment, resolveAttachmentUrl } from "../../lib/attachments";
import { cleanReasoningForDisplay } from "../../lib/reasoning";
import type {
  A2ATaskRecord,
  AttachmentRecord,
  BusEvent,
  MessageRecord,
  RunRecord,
} from "../../types/jarvis";
import { MarkdownBody } from "../MarkdownBody";
import { ToolStepCard, summarizeToolOutcome } from "../ToolStepCard";
import { VisualEvidenceStrip } from "./BrowserEvidence";
import type { VisualEvidenceItem } from "./types";

export const ToolBatchGroup: React.FC<{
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

export const CleanLiveStatusStrip: React.FC<{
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

export const ThinkingBlock: React.FC<{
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
