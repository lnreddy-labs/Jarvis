import React, { useEffect, useMemo, useRef, useState } from "react";
import type { MessageRecord, SwarmRecord, SwarmWorkerRecord } from "../../types/jarvis";
import { MarkdownBody } from "../MarkdownBody";
import { ToolStepCard } from "../ToolStepCard";
import {
  AssistantHexBadge,
  CollapsiblePromptBubble,
  GitDiffIcon,
  RefreshIcon,
  ThreadThinkingBlock,
  WorkerToolBatch,
} from "./SwarmPrimitives";
import { formatClockTime, groupWorkerMessages, type ActiveStageThread } from "./types";

export interface SwarmThreadStageProps {
  activeSwarm: SwarmRecord;
  activeStageThread: ActiveStageThread;
  availableModels: string[];
  threadMessages: MessageRecord[];
  threadLoading: boolean;
  threadSteerText: string;
  sendingThreadSteer: boolean;
  switchingModelWorkerId: string | null;
  retryingWorkerId: string | null;
  stoppingWorkerId: string | null;
  onBackToBoard: () => void;
  onSwitchWorkerModel: (worker: SwarmWorkerRecord, nextModel: string) => void;
  onOpenDiffModal: (worker: SwarmWorkerRecord) => void;
  onRetryWorker: (worker: SwarmWorkerRecord) => void;
  onStopWorker: (worker: SwarmWorkerRecord) => void;
  onRefreshThread: () => void;
  onOpenThread: (threadId: string) => void;
  onThreadSteerTextChange: (value: string) => void;
  onQuickSteerSubmit: (e?: React.FormEvent) => void;
}

export const SwarmThreadStage: React.FC<SwarmThreadStageProps> = ({
  activeSwarm,
  activeStageThread,
  availableModels,
  threadMessages,
  threadLoading,
  threadSteerText,
  sendingThreadSteer,
  switchingModelWorkerId,
  retryingWorkerId,
  stoppingWorkerId,
  onBackToBoard,
  onSwitchWorkerModel,
  onOpenDiffModal,
  onRetryWorker,
  onStopWorker,
  onRefreshThread,
  onOpenThread,
  onThreadSteerTextChange,
  onQuickSteerSubmit,
}) => {
  const [copiedThreadMsgId, setCopiedThreadMsgId] = useState<string | null>(null);
  const threadFeedRef = useRef<HTMLDivElement | null>(null);
  const prevThreadCountRef = useRef(0);

  // Keep reference to activeSwarm.id in reset dependency if swarm changes
  useEffect(() => {
    prevThreadCountRef.current = 0;
  }, [activeStageThread.key, activeSwarm.id]);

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
  }, [threadMessages.length, activeStageThread.key]);

  const threadSegments = useMemo(
    () => groupWorkerMessages(threadMessages.slice(-80)),
    [threadMessages]
  );

  const activeWorkerModelOptions = useMemo(() => {
    const out: string[] = [];
    const seen = new Set<string>();
    const current = activeStageThread.worker?.model?.trim();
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
  }, [availableModels, activeStageThread.worker?.model]);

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

  return (
    <>
      {/* Mode B: Worker or Coordinator Full-Width Thread View Header (42px) */}
      <div className="swarm-stage-head is-thread">
        <div className="swarm-stage-head-left">
          <button type="button" className="swarm-back-btn" onClick={onBackToBoard}>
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
            <span className="swarm-stage-role truncate" title={activeStageThread.role}>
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
                        onSwitchWorkerModel(activeStageThread.worker!, e.target.value)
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
                onClick={() => onOpenDiffModal(activeStageThread.worker!)}
                title={`Inspect diff and merge @${activeStageThread.rosterName} worktree`}
              >
                <GitDiffIcon />
                <span>Diff / Merge</span>
              </button>
            )}
          {activeStageThread.worker &&
            (activeStageThread.status === "error" || activeStageThread.status === "stopped") && (
              <button
                type="button"
                className="swarm-mini-btn is-retry"
                disabled={retryingWorkerId === activeStageThread.worker.id}
                onClick={() => onRetryWorker(activeStageThread.worker!)}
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
                onClick={() => onStopWorker(activeStageThread.worker!)}
              >
                {stoppingWorkerId === activeStageThread.worker.id ? "Stopping…" : "Stop"}
              </button>
            )}
          <button
            type="button"
            className="swarm-icon-btn"
            disabled={threadLoading}
            onClick={onRefreshThread}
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
              No thread started for <code>@{activeStageThread.rosterName}</code> yet. Send a quick
              steer message below to wake them immediately.
            </div>
          ) : threadLoading && threadMessages.length === 0 ? (
            <div className="swarm-stage-empty">
              Loading <code>@{activeStageThread.rosterName}</code> thread…
            </div>
          ) : threadSegments.length === 0 && !activeStageThread.isWorking ? (
            <div className="swarm-stage-empty">
              No messages in <code>@{activeStageThread.rosterName}</code>&apos;s thread yet. Send a
              quick steer message below to wake them immediately.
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
                      <span className="thread-speaker-pill">@{activeStageThread.rosterName}</span>
                      {activeStageThread.model && (
                        <span className="thread-model-pill" title={activeStageThread.model}>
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
                    <span className="thread-speaker-pill">@{activeStageThread.rosterName}</span>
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
      <form className="swarm-composer" onSubmit={onQuickSteerSubmit}>
        <div className="swarm-composer-inner">
          <div className="swarm-composer-row">
            <textarea
              className="swarm-composer-input"
              value={threadSteerText}
              onChange={(e) => onThreadSteerTextChange(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  onQuickSteerSubmit();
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
  );
};
