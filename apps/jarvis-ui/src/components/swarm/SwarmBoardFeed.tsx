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

type BoardFilterKind = "all" | "done" | "errors" | "briefs";

export interface SwarmBoardFeedProps {
  activeSwarm: SwarmRecord;
  messages: SwarmMessageRecord[];
  isEmbedded: boolean;
  loadingDetail: boolean;
  hasOlderMessages: boolean;
  loadingOlderMessages: boolean;
  composerText: string;
  sendingMsg: boolean;
  composerRef: React.MutableRefObject<HTMLTextAreaElement | null>;
  onComposerTextChange: (value: string) => void;
  onInsertMention: (target: string) => void;
  onPostSteerMessage: (e?: React.FormEvent) => Promise<boolean>;
  onMentionClick: (mention: string) => void;
  onRefreshSwarm: (swarmId: string) => void;
  onLoadOlderMessages: () => Promise<number>;
}

export const SwarmBoardFeed: React.FC<SwarmBoardFeedProps> = ({
  activeSwarm,
  messages,
  isEmbedded,
  loadingDetail,
  hasOlderMessages,
  loadingOlderMessages,
  composerText,
  sendingMsg,
  composerRef,
  onComposerTextChange,
  onInsertMention,
  onPostSteerMessage,
  onMentionClick,
  onRefreshSwarm,
  onLoadOlderMessages,
}) => {
  const [mentionQuery, setMentionQuery] = useState<{ start: number; query: string } | null>(null);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [showJumpLatest, setShowJumpLatest] = useState(false);
  const [unreadFromSeq, setUnreadFromSeq] = useState<number | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [kindFilter, setKindFilter] = useState<BoardFilterKind>("all");
  const [authorFilter, setAuthorFilter] = useState<string | null>(null);

  const feedRef = useRef<HTMLDivElement | null>(null);
  const prevMaxSeqRef = useRef(0);

  // Reset board scroll tracking and filters only when switching swarms
  useEffect(() => {
    prevMaxSeqRef.current = 0;
    setShowJumpLatest(false);
    setUnreadFromSeq(null);
    setSearchQuery("");
    setKindFilter("all");
    setAuthorFilter(null);
  }, [activeSwarm.id]);

  // Auto-scroll shared board feed when newer messages arrive if near bottom;
  // otherwise mark the first unseen seq with a subtle "New" divider.
  useEffect(() => {
    const el = feedRef.current;
    if (!el) return;
    const latestSeq = messages.length > 0 ? messages[messages.length - 1].seq : 0;
    const prevMaxSeq = prevMaxSeqRef.current;
    if (latestSeq <= prevMaxSeq) {
      return;
    }
    prevMaxSeqRef.current = latestSeq;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (prevMaxSeq === 0 || distanceFromBottom < 140) {
      el.scrollTo({ top: el.scrollHeight, behavior: prevMaxSeq === 0 ? "auto" : "smooth" });
      setShowJumpLatest(false);
      setUnreadFromSeq(null);
    } else {
      const firstNew = messages.find((m) => m.seq > prevMaxSeq);
      if (firstNew) {
        setUnreadFromSeq((curr) => (curr === null ? firstNew.seq : Math.min(curr, firstNew.seq)));
      }
      setShowJumpLatest(true);
    }
  }, [messages, activeSwarm.id]);

  const handleLoadOlderClick = async () => {
    const el = feedRef.current;
    const prevScrollHeight = el?.scrollHeight ?? 0;
    const prevScrollTop = el?.scrollTop ?? 0;
    const added = await onLoadOlderMessages();
    if (added > 0 && el) {
      window.requestAnimationFrame(() => {
        const delta = el.scrollHeight - prevScrollHeight;
        if (delta > 0) {
          el.scrollTop = prevScrollTop + delta;
        }
      });
    }
  };

  const hasActiveFilters = Boolean(
    searchQuery.trim() || kindFilter !== "all" || authorFilter !== null
  );

  const filteredMessages = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    const authorLower = authorFilter ? authorFilter.toLowerCase() : null;
    return messages.filter((msg) => {
      if (authorLower && msg.sender.replace(/^@/, "").toLowerCase() !== authorLower) {
        return false;
      }
      if (kindFilter !== "all") {
        const kindNorm = msg.kind.toLowerCase();
        const eventTag = getBoardEventTag(msg.content);
        if (kindFilter === "done") {
          if (kindNorm !== "done" && !/\b\[done\]/i.test(msg.content)) return false;
        } else if (kindFilter === "briefs") {
          if (kindNorm !== "brief") return false;
        } else if (kindFilter === "errors") {
          const isErrorMsg =
            kindNorm === "error" ||
            eventTag === "stopped" ||
            eventTag === "watchdog" ||
            /\b(error|failed|conflict)\b/i.test(msg.content);
          if (!isErrorMsg) return false;
        }
      }
      if (q) {
        const haystack = `${msg.sender} ${msg.kind} #${msg.seq} ${msg.content}`.toLowerCase();
        if (!haystack.includes(q)) return false;
      }
      return true;
    });
  }, [messages, searchQuery, kindFilter, authorFilter]);

  const firstUnreadMessageId = useMemo(() => {
    if (unreadFromSeq === null) return null;
    const found = filteredMessages.find((m) => m.seq >= unreadFromSeq);
    return found?.id ?? null;
  }, [filteredMessages, unreadFromSeq]);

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

      {/* Compact Board Filter Bar */}
      <div className="swarm-filter-bar" role="search" aria-label="Filter swarm board">
        <div className="swarm-filter-search-wrap">
          <input
            type="text"
            className="swarm-filter-search"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="Search board…"
            aria-label="Search board messages"
          />
          {searchQuery && (
            <button
              type="button"
              className="swarm-filter-search-clear"
              onClick={() => setSearchQuery("")}
              aria-label="Clear search"
            >
              ×
            </button>
          )}
        </div>

        <div className="swarm-filter-pills" role="group" aria-label="Message kind filter">
          {(
            [
              ["all", "All"],
              ["done", "Done"],
              ["errors", "Errors"],
              ["briefs", "Briefs"],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              className={`swarm-filter-pill ${kindFilter === id ? "is-active" : ""}`}
              onClick={() => setKindFilter(id)}
            >
              {label}
            </button>
          ))}
        </div>

        {authorFilter && (
          <button
            type="button"
            className="swarm-filter-author-chip"
            onClick={() => setAuthorFilter(null)}
            title="Clear author filter"
          >
            <span>from: {authorFilter === "user" ? "user" : `@${authorFilter}`}</span>
            <span aria-hidden="true">×</span>
          </button>
        )}

        {hasActiveFilters && (
          <div className="swarm-filter-meta">
            <span className="swarm-filter-count">
              {filteredMessages.length} / {messages.length}
            </span>
            <button
              type="button"
              className="swarm-filter-reset"
              onClick={() => {
                setSearchQuery("");
                setKindFilter("all");
                setAuthorFilter(null);
              }}
            >
              Clear
            </button>
          </div>
        )}
      </div>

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
            if (dist <= 40 && unreadFromSeq !== null) {
              setUnreadFromSeq(null);
            }
          }}
        >
          <div className="swarm-feed-inner">
            {hasOlderMessages && (
              <div className="swarm-load-older-row">
                <button
                  type="button"
                  className="swarm-load-older-btn"
                  disabled={loadingOlderMessages}
                  onClick={() => void handleLoadOlderClick()}
                >
                  {loadingOlderMessages
                    ? "Loading older messages…"
                    : `Load older messages (showing ${messages.length} of ${activeSwarm.message_count})`}
                </button>
              </div>
            )}

            {filteredMessages.map((msg) => {
              const senderClean = msg.sender.replace(/^@/, "");
              const senderLower = senderClean.toLowerCase();
              const isCoord = senderLower === "coordinator";
              const isUser = senderLower === "user";
              const kindNorm = msg.kind.toLowerCase();
              const eventTag = getBoardEventTag(msg.content);
              const mentions = extractMentions(msg);
              const isAuthorFiltered = authorFilter?.toLowerCase() === senderLower;

              return (
                <React.Fragment key={msg.id}>
                  {firstUnreadMessageId === msg.id && (
                    <div className="swarm-unread-divider" role="separator" aria-label="New messages">
                      <span>New</span>
                    </div>
                  )}
                  <article
                    className={`swarm-msg-card sender-${
                      isUser ? "user" : isCoord ? "coordinator" : "worker"
                    } kind-${kindNorm}${eventTag ? ` event-${eventTag}` : ""}`}
                  >
                    <div className="swarm-msg-header">
                      <div className="swarm-msg-meta-left">
                        <span className="swarm-seq-pill">#{msg.seq}</span>
                        <button
                          type="button"
                          className={`swarm-sender-pill is-clickable ${
                            isCoord ? "is-coordinator" : isUser ? "is-user" : ""
                          }${eventTag ? ` is-${eventTag}` : ""}${
                            isAuthorFiltered ? " is-filtered" : ""
                          }`}
                          onClick={() =>
                            setAuthorFilter((prev) =>
                              prev?.toLowerCase() === senderLower ? null : senderClean
                            )
                          }
                          title={
                            isAuthorFiltered
                              ? "Click to clear author filter"
                              : `Filter board by ${isUser ? "user" : `@${senderClean}`}`
                          }
                        >
                          {isUser ? "user" : `@${senderClean}`}
                        </button>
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
                </React.Fragment>
              );
            })}

            {messages.length === 0 && (
              <div className="swarm-stage-empty">
                The shared board is ready. Post a message below with <code>@all</code>,{" "}
                <code>@coordinator</code>, or <code>@worker</code> to wake agents and steer
                execution.
              </div>
            )}

            {messages.length > 0 && filteredMessages.length === 0 && (
              <div className="swarm-stage-empty">
                No messages match the current filter.{" "}
                <button
                  type="button"
                  className="swarm-filter-reset-inline"
                  onClick={() => {
                    setSearchQuery("");
                    setKindFilter("all");
                    setAuthorFilter(null);
                  }}
                >
                  Clear filters
                </button>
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
              setUnreadFromSeq(null);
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
