import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { SwarmMessageRecord, SwarmRecord } from "../../types/jarvis";
import { MarkdownBody } from "../MarkdownBody";
import { RefreshIcon } from "./SwarmPrimitives";
import {
  extractMentions,
  formatClockTime,
  formatKindLabel,
  getBoardEventTag,
  type MentionTarget,
} from "./types";

export interface SwarmBoardFeedProps {
  activeSwarm: SwarmRecord;
  messages: SwarmMessageRecord[];
  isEmbedded: boolean;
  loadingDetail: boolean;
  composerText: string;
  sendingMsg: boolean;
  composerRef: React.MutableRefObject<HTMLTextAreaElement | null>;
  onComposerTextChange: (value: string) => void;
  onInsertMention: (target: string) => void;
  onPostSteerMessage: (e?: React.FormEvent) => Promise<boolean>;
  onMentionClick: (mention: string) => void;
  onRefreshSwarm: (swarmId: string) => void;
}

export const SwarmBoardFeed: React.FC<SwarmBoardFeedProps> = ({
  activeSwarm,
  messages,
  isEmbedded,
  loadingDetail,
  composerText,
  sendingMsg,
  composerRef,
  onComposerTextChange,
  onInsertMention,
  onPostSteerMessage,
  onMentionClick,
  onRefreshSwarm,
}) => {
  const [mentionQuery, setMentionQuery] = useState<{ start: number; query: string } | null>(null);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [showJumpLatest, setShowJumpLatest] = useState(false);
  const feedRef = useRef<HTMLDivElement | null>(null);
  const prevMsgCountRef = useRef(0);

  // Reset board scroll tracking when switching swarms
  useEffect(() => {
    prevMsgCountRef.current = 0;
    setShowJumpLatest(false);
  }, [activeSwarm.id]);

  // Auto-scroll shared board feed when new messages arrive if near bottom
  useEffect(() => {
    const el = feedRef.current;
    if (!el) return;
    const prevCount = prevMsgCountRef.current;
    prevMsgCountRef.current = messages.length;
    if (messages.length > prevCount) {
      const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
      if (prevCount === 0 || distanceFromBottom < 140) {
        el.scrollTo({ top: el.scrollHeight, behavior: prevCount === 0 ? "auto" : "smooth" });
        setShowJumpLatest(false);
      } else {
        setShowJumpLatest(true);
      }
    }
  }, [messages.length, activeSwarm.id]);

  // @ mention autocomplete targets for the Shared Board Steer input
  const mentionTargets = useMemo<MentionTarget[]>(() => {
    const out: MentionTarget[] = [
      { handle: "all", meta: "Wake all agents" },
      { handle: "coordinator", meta: "Lead", isLead: true },
    ];
    for (const w of activeSwarm.workers) {
      out.push({
        handle: w.roster_name,
        meta: w.role?.trim() || w.agent_id,
      });
    }
    return out;
  }, [activeSwarm.workers]);

  const filteredMentions = useMemo(() => {
    if (!mentionQuery) return [];
    const q = mentionQuery.query.toLowerCase();
    return mentionTargets.filter(
      (t) => t.handle.toLowerCase().startsWith(q) || t.handle.toLowerCase().includes(q)
    );
  }, [mentionQuery, mentionTargets]);

  const updateMentionQueryFromInput = useCallback((value: string, cursorPos: number | null) => {
    const pos = cursorPos ?? value.length;
    const prefix = value.slice(0, pos);
    const match = /(^|\s)@([a-zA-Z0-9_-]*)$/.exec(prefix);
    if (match) {
      const start = pos - match[2].length - 1;
      setMentionQuery({ start, query: match[2] });
      setMentionIndex(0);
    } else {
      setMentionQuery(null);
    }
  }, []);

  const applyMentionSelection = useCallback(
    (handle: string) => {
      if (!mentionQuery) {
        onInsertMention(handle);
        return;
      }
      const el = composerRef.current;
      const cursorPos = el?.selectionStart ?? composerText.length;
      const before = composerText.slice(0, mentionQuery.start);
      const after = composerText.slice(cursorPos);
      const inserted = `@${handle} `;
      const next = `${before}${inserted}${after}`;
      onComposerTextChange(next);
      setMentionQuery(null);
      setMentionIndex(0);
      window.requestAnimationFrame(() => {
        if (!composerRef.current) return;
        const nextCursor = before.length + inserted.length;
        composerRef.current.focus();
        composerRef.current.setSelectionRange(nextCursor, nextCursor);
      });
    },
    [composerRef, composerText, mentionQuery, onComposerTextChange, onInsertMention]
  );

  const submitSteer = async (e?: React.FormEvent) => {
    const sent = await onPostSteerMessage(e);
    if (sent) {
      setMentionQuery(null);
    }
  };

  const handleComposerChange = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    const val = e.target.value;
    onComposerTextChange(val);
    updateMentionQueryFromInput(val, e.target.selectionStart);
  };

  const handleComposerKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (mentionQuery && filteredMentions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setMentionIndex((prev) => (prev + 1) % filteredMentions.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setMentionIndex((prev) => (prev - 1 + filteredMentions.length) % filteredMentions.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey)) {
        e.preventDefault();
        const picked = filteredMentions[mentionIndex] ?? filteredMentions[0];
        if (picked) applyMentionSelection(picked.handle);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setMentionQuery(null);
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void submitSteer();
    }
  };

  const steerPlaceholder = useMemo(() => {
    const firstWorker = activeSwarm.workers[0]?.roster_name;
    const hint = firstWorker ? `@all, @coordinator, @${firstWorker}` : "@all or @coordinator";
    return `Steer the swarm… type @ to mention ${hint} (Enter to send)`;
  }, [activeSwarm.workers]);

  return (
    <>
      {/* Slim Shared Board Stage Header (standalone only; embedded shows # Shared Board in Roster strip) */}
      {!isEmbedded && (
        <div className="swarm-stage-head">
          <div className="swarm-stage-head-left">
            <span className="swarm-stage-hash" aria-hidden="true">
              #
            </span>
            <h2 className="swarm-stage-title">Shared Board</h2>
            <span className="swarm-pane-count">{messages.length}</span>
          </div>
          <div className="swarm-stage-head-right">
            <button
              type="button"
              className="swarm-icon-btn"
              disabled={loadingDetail}
              onClick={() => onRefreshSwarm(activeSwarm.id)}
              title="Refresh swarm board"
              aria-label="Refresh swarm board"
            >
              <RefreshIcon spinning={loadingDetail} />
            </button>
          </div>
        </div>
      )}

      {/* Spacious #seq-ordered Message Feed */}
      <div className="swarm-feed-wrap">
        <div
          ref={feedRef}
          className="swarm-feed"
          onScroll={() => {
            const el = feedRef.current;
            if (!el) return;
            const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
            setShowJumpLatest(dist > 140);
          }}
        >
          <div className="swarm-feed-inner">
            {messages.map((msg) => {
              const senderLower = msg.sender.toLowerCase();
              const isCoord = senderLower === "coordinator";
              const isUser = senderLower === "user";
              const kindNorm = msg.kind.toLowerCase();
              const eventTag = getBoardEventTag(msg.content);
              const mentions = extractMentions(msg);

              return (
                <article
                  key={msg.id}
                  className={`swarm-msg-card sender-${
                    isUser ? "user" : isCoord ? "coordinator" : "worker"
                  } kind-${kindNorm}${eventTag ? ` event-${eventTag}` : ""}`}
                >
                  <div className="swarm-msg-header">
                    <div className="swarm-msg-meta-left">
                      <span className="swarm-seq-pill">#{msg.seq}</span>
                      <span
                        className={`swarm-sender-pill ${
                          isCoord ? "is-coordinator" : isUser ? "is-user" : ""
                        }${eventTag ? ` is-${eventTag}` : ""}`}
                      >
                        {isUser ? "user" : `@${msg.sender.replace(/^@/, "")}`}
                      </span>
                      <span
                        className={`swarm-kind-pill ${
                          eventTag ? `kind-${eventTag}` : `kind-${kindNorm}`
                        }`}
                      >
                        {eventTag ?? formatKindLabel(msg.kind)}
                      </span>
                    </div>
                    <span className="swarm-msg-time" title={msg.created_at}>
                      {formatClockTime(msg.created_at)}
                    </span>
                  </div>

                  {mentions.length > 0 && (
                    <div className="swarm-mentions-row">
                      {mentions.map((m) => (
                        <button
                          key={m}
                          type="button"
                          className="swarm-mention-pill"
                          onClick={() => onMentionClick(m)}
                          title={`Open or ping @${m}`}
                        >
                          @{m}
                        </button>
                      ))}
                    </div>
                  )}

                  <div className="swarm-msg-body">
                    <MarkdownBody content={msg.content} />
                  </div>
                </article>
              );
            })}

            {messages.length === 0 && (
              <div className="swarm-stage-empty">
                The shared board is ready. Post a message below with <code>@all</code>,{" "}
                <code>@coordinator</code>, or <code>@worker</code> to wake agents and steer
                execution.
              </div>
            )}
          </div>
        </div>

        {showJumpLatest && (
          <button
            type="button"
            className="swarm-jump-latest"
            onClick={() => {
              const el = feedRef.current;
              if (el) {
                el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
              }
              setShowJumpLatest(false);
            }}
          >
            ↓ Jump to latest
          </button>
        )}
      </div>

      {/* Clean Full-Width Bottom Steer Bar with @ Mention Autocomplete */}
      <form className="swarm-composer" onSubmit={(e) => void submitSteer(e)}>
        <div className="swarm-composer-inner">
          {mentionQuery && filteredMentions.length > 0 && (
            <div className="swarm-mention-popover" role="listbox" aria-label="Mention target">
              {filteredMentions.map((item, idx) => (
                <button
                  key={item.handle}
                  type="button"
                  role="option"
                  aria-selected={idx === mentionIndex}
                  className={`swarm-mention-option ${idx === mentionIndex ? "is-active" : ""}`}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    applyMentionSelection(item.handle);
                  }}
                  onMouseEnter={() => setMentionIndex(idx)}
                >
                  <span
                    className={`swarm-mention-option-handle ${
                      item.isLead ? "is-coordinator" : ""
                    }`}
                  >
                    @{item.handle}
                  </span>
                  <span className="swarm-mention-option-meta truncate">{item.meta}</span>
                </button>
              ))}
            </div>
          )}

          <div className="swarm-composer-row">
            <textarea
              ref={composerRef}
              className="swarm-composer-input"
              value={composerText}
              onChange={handleComposerChange}
              onKeyDown={handleComposerKeyDown}
              onBlur={() => {
                window.setTimeout(() => setMentionQuery(null), 120);
              }}
              placeholder={steerPlaceholder}
              rows={1}
            />
            <button
              type="submit"
              className="swarm-send-btn"
              disabled={sendingMsg || !composerText.trim()}
            >
              {sendingMsg ? "Sending…" : "Steer"}
            </button>
          </div>
        </div>
      </form>
    </>
  );
};
