import React, { useEffect, useState } from "react";
import { isImageAttachment, resolveAttachmentUrl } from "../../lib/attachments";
import type { ApprovalDecisionPayload } from "../../lib/client";
import { stripSeenThoughtSections } from "../../lib/reasoning";
import { browserActions } from "../../state/browserStore";
import type {
  A2ATaskRecord,
  AgentSummary,
  ApprovalRecord,
  AttachmentRecord,
  BusEvent,
  ClarificationRecord,
  RunRecord,
  SubagentRunRecord,
  ThreadRecord,
} from "../../types/jarvis";
import { ApprovalCard } from "../ApprovalCard";
import { MessageAttachments } from "../AttachmentChips";
import { ClarificationCard } from "../ClarificationCard";
import { DeliverableActions } from "../DeliverableActions";
import { LiveActivityCard } from "../LiveActivityCard";
import { MarkdownBody } from "../MarkdownBody";
import { SpeakButton } from "../SpeakButton";
import { InlineSubagentStrip } from "../SubagentMonitor";
import { ToolStepCard } from "../ToolStepCard";
import {
  CleanLiveStatusStrip,
  ThinkingBlock,
  ToolBatchGroup,
} from "./ActivityPrimitives";
import { VisualEvidenceStrip } from "./BrowserEvidence";
import { EmptyThreadHero } from "./EmptyThreadHero";
import type { StreamSegment, VisualEvidenceItem } from "./types";
import { formatAgentFallbackLabel } from "./utils";

export interface MessageCanvasProps {
  thread: ThreadRecord;
  isEmptyThread: boolean;
  streamSegments: StreamSegment[];
  cleanComms: boolean;
  agentById: Map<string, AgentSummary>;
  assistantDisplayName: string;
  streamingAgentId: string | null;
  streamingAgent?: AgentSummary;
  streamingDisplayName: string;
  streamingText: string | null;
  reasoningText: string | null;
  pendingApprovals: ApprovalRecord[];
  pendingClarifications: ClarificationRecord[];
  activeRun: RunRecord | null;
  liveTasks: A2ATaskRecord[];
  liveEvents: BusEvent[];
  subagents: SubagentRunRecord[];
  preferredName: string | null;
  onSavePreferredName?: (name: string) => Promise<void> | void;
  onSelectQuickPrompt: (prompt: string) => void;
  onPreviewImage: (att: AttachmentRecord) => void;
  onApprovePlan: () => void;
  onOpenWikiLink?: (target: string) => void;
  onOpenFile?: (filePath: string, line?: number) => void;
  onSaveToWiki?: (content: string, title: string, threadId?: string) => Promise<void> | void;
  onDecideApproval: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onAnswerClarification?: (
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) => Promise<void>;
  onOpenThread?: (threadId: string) => void;
  onInspectSubagent?: (subagentId: string) => void;
  onOpenSubagentMonitor?: () => void;
  onToggleLinkedWork?: () => void;
  scrollContainerRef: React.RefObject<HTMLDivElement>;
  bottomRef: React.RefObject<HTMLDivElement>;
  onScroll: () => void;
  showJumpBottom: boolean;
  onScrollToLatest: () => void;
}

export const MessageCanvas: React.FC<MessageCanvasProps> = ({
  thread,
  isEmptyThread,
  streamSegments,
  cleanComms,
  agentById,
  assistantDisplayName,
  streamingAgentId,
  streamingAgent,
  streamingDisplayName,
  streamingText,
  reasoningText,
  pendingApprovals,
  pendingClarifications,
  activeRun,
  liveTasks,
  liveEvents,
  subagents,
  preferredName,
  onSavePreferredName,
  onSelectQuickPrompt,
  onPreviewImage,
  onApprovePlan,
  onOpenWikiLink,
  onOpenFile,
  onSaveToWiki,
  onDecideApproval,
  onAnswerClarification,
  onOpenThread,
  onInspectSubagent,
  onOpenSubagentMonitor,
  onToggleLinkedWork,
  scrollContainerRef,
  bottomRef,
  onScroll,
  showJumpBottom,
  onScrollToLatest,
}) => {
  const [liveTraceExpanded, setLiveTraceExpanded] = useState(false);
  const [copiedMsgId, setCopiedMsgId] = useState<string | null>(null);

  useEffect(() => {
    setLiveTraceExpanded(false);
  }, [activeRun?.id, thread.id]);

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

  return (
    <>
      {/* Main Scrollable Canvas */}
      <div
        ref={scrollContainerRef}
        onScroll={onScroll}
        className={`message-list mc-scroll-area ${isEmptyThread ? "is-empty" : ""}`}
      >
        <div className="message-column mc-column">
          {isEmptyThread ? (
            <EmptyThreadHero
              threadId={thread.id}
              preferredName={preferredName}
              onSavePreferredName={onSavePreferredName}
              onSelectQuickPrompt={onSelectQuickPrompt}
            />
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
                        onPreviewImage={onPreviewImage}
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
                        onPreviewImage={onPreviewImage}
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

                  const currSpeaker = msgAgentId || thread.agent_id?.trim() || "jarvis";
                  let isContinuationOfSameSpeaker = false;
                  for (let i = segIdx - 1; i >= 0; i -= 1) {
                    const prevSeg = streamSegments[i];
                    if (prevSeg.kind === "tool-group" || prevSeg.message.role === "tool") {
                      continue;
                    }
                    if (prevSeg.message.role === "assistant") {
                      const prevSpeaker =
                        prevSeg.message.agent_id?.trim() || thread.agent_id?.trim() || "jarvis";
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
                      className={`mc-assistant-turn${
                        isContinuationOfSameSpeaker ? " is-continuation" : ""
                      }`}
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

                      {m.attachments &&
                        m.attachments.length > 0 &&
                        (() => {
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
                                  onPreviewImage={onPreviewImage}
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
                          onApprovePlan={onApprovePlan}
                          onOpenWikiLink={onOpenWikiLink}
                          onOpenFile={onOpenFile}
                        />
                      </div>

                      {isLastAssistantInTurn && (
                        <div className="mc-assistant-actions mc-assistant-indent">
                          <SpeakButton messageId={m.id} content={m.content} />
                          <DeliverableActions
                            content={m.content}
                            title={thread.title || "Jarvis Deliverable"}
                            onSaveToWiki={
                              onSaveToWiki
                                ? (c, t) => onSaveToWiki(c, t, thread.id)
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

              {(streamingText || (reasoningText && reasoningText.trim().length > 0)) &&
                (() => {
                  const streamingSpeaker =
                    streamingAgentId || thread.agent_id?.trim() || "jarvis";
                  let isStreamingContinuation = false;
                  for (let i = streamSegments.length - 1; i >= 0; i -= 1) {
                    const prevSeg = streamSegments[i];
                    if (prevSeg.kind === "tool-group" || prevSeg.message.role === "tool") {
                      continue;
                    }
                    if (prevSeg.message.role === "assistant") {
                      const prevSpeaker =
                        prevSeg.message.agent_id?.trim() || thread.agent_id?.trim() || "jarvis";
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
                          <MarkdownBody
                            content={streamingText}
                            onOpenWikiLink={onOpenWikiLink}
                            onOpenFile={onOpenFile}
                          />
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
            onClick={onScrollToLatest}
            aria-label="Jump to latest message"
          >
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <line x1="12" y1="5" x2="12" y2="19" />
              <polyline points="19 12 12 19 5 12" />
            </svg>
            <span>Jump to latest</span>
          </button>
        </div>
      )}
    </>
  );
};
