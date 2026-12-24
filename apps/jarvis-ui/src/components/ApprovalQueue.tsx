import React, { useMemo } from "react";
import type { ApprovalDecisionPayload } from "../lib/client";
import type { ApprovalRecord, StandingRule } from "../types/jarvis";
import { ApprovalCard } from "./ApprovalCard";
import "../surfaces/activity/CalmActivity.css";

interface ApprovalQueueProps {
  approvals: ApprovalRecord[];
  rules: StandingRule[];
  fullPage?: boolean;
  pendingClarificationsCount?: number;
  onDecide: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onRevokeRule: (ruleId: string) => Promise<void>;
  onOpenThread?: (threadId: string) => void;
}

interface DecisionGroup {
  key: string;
  tool_name: string;
  agent_id: string;
  status: ApprovalRecord["status"];
  thread_id: string;
  count: number;
  earliestMs: number | null;
  latestMs: number | null;
}

const GROUP_WINDOW_MS = 30 * 60 * 1000;

function parseTimestampMs(iso?: string | null): number | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : null;
}

function formatTimeShort(ms: number): string {
  return new Date(ms).toLocaleTimeString([], {
    hour: "numeric",
    minute: "2-digit",
  });
}

function formatDecisionTimeRange(earliestMs: number | null, latestMs: number | null): string {
  if (earliestMs === null && latestMs === null) return "";
  const startMs = earliestMs ?? latestMs ?? 0;
  const endMs = latestMs ?? earliestMs ?? 0;
  const startStr = formatTimeShort(startMs);
  const endStr = formatTimeShort(endMs);
  if (startStr === endStr) return startStr;

  const amPmRe = /^(.+?)\s*([AP]M)$/i;
  const m1 = amPmRe.exec(startStr);
  const m2 = amPmRe.exec(endStr);
  if (m1 && m2 && m1[2].toUpperCase() === m2[2].toUpperCase()) {
    return `${m1[1]}–${m2[1]} ${m2[2]}`;
  }
  return `${startStr}–${endStr}`;
}

function formatStatusLabel(status: ApprovalRecord["status"]): string {
  switch (status) {
    case "approved":
      return "Approved";
    case "rejected":
      return "Rejected";
    case "expired":
      return "Expired";
    default:
      return status;
  }
}

function groupConsecutiveDecisions(items: ApprovalRecord[]): DecisionGroup[] {
  const groups: DecisionGroup[] = [];

  for (const item of items) {
    const itemMs = parseTimestampMs(item.decided_at ?? item.created_at);
    const prev = groups[groups.length - 1];

    const withinWindow =
      !prev ||
      itemMs === null ||
      prev.latestMs === null ||
      prev.earliestMs === null ||
      (Math.abs(itemMs - prev.latestMs) <= GROUP_WINDOW_MS &&
        Math.abs(itemMs - prev.earliestMs) <= GROUP_WINDOW_MS);

    if (
      prev &&
      prev.tool_name === item.tool_name &&
      prev.agent_id === item.agent_id &&
      prev.status === item.status &&
      prev.thread_id === item.thread_id &&
      withinWindow
    ) {
      prev.count += 1;
      if (itemMs !== null) {
        prev.earliestMs = prev.earliestMs === null ? itemMs : Math.min(prev.earliestMs, itemMs);
        prev.latestMs = prev.latestMs === null ? itemMs : Math.max(prev.latestMs, itemMs);
      }
    } else {
      groups.push({
        key: item.id,
        tool_name: item.tool_name,
        agent_id: item.agent_id,
        status: item.status,
        thread_id: item.thread_id,
        count: 1,
        earliestMs: itemMs,
        latestMs: itemMs,
      });
    }
  }

  return groups;
}

export const ApprovalQueue: React.FC<ApprovalQueueProps> = ({
  approvals,
  rules,
  fullPage = false,
  pendingClarificationsCount = 0,
  onDecide,
  onRevokeRule,
  onOpenThread,
}) => {
  const pending = useMemo(
    () => approvals.filter((a) => a.status === "pending"),
    [approvals]
  );

  const groupedHistory = useMemo(() => {
    const decided = approvals.filter((a) => a.status !== "pending").slice(0, 60);
    return groupConsecutiveDecisions(decided).slice(0, 15);
  }, [approvals]);

  if (fullPage) {
    const allClear = pending.length === 0 && pendingClarificationsCount === 0;

    return (
      <div className="act-inbox-wrap">
        {allClear ? (
          <div className="act-clear-banner" role="status">
            <span className="act-clear-check" aria-hidden="true">
              ✓
            </span>
            <span>All clear — nothing waiting for your approval</span>
          </div>
        ) : (
          pending.length > 0 && (
            <section className="act-section">
              <div className="act-section-head">
                <span className="act-section-title">
                  Waiting for approval ({pending.length})
                </span>
              </div>
              <div className="stack">
                {pending.map((item) => (
                  <ApprovalCard
                    key={item.id}
                    item={item}
                    variant="inline"
                    onDecide={onDecide}
                    onJumpToThread={onOpenThread}
                  />
                ))}
              </div>
            </section>
          )
        )}

        {rules.length > 0 && (
          <section className="act-section">
            <div className="act-section-head">
              <span className="act-section-title">
                Active standing rules ({rules.length})
              </span>
            </div>
            <div className="act-compact-list">
              {rules.map((r) => (
                <div key={r.id} className="act-rule-row">
                  <div className="act-rule-main">
                    <span className="act-rule-tool">
                      {r.tool_pattern || r.tool_name || "*"}
                    </span>
                    <span className="act-decision-sep" aria-hidden="true">
                      ·
                    </span>
                    <span>{r.agent_id || "all specialists"}</span>
                    <span className="act-rule-meta">
                      {r.expires_at
                        ? `· expires ${new Date(r.expires_at).toLocaleString()}`
                        : "· no expiry"}
                      {r.note ? ` · ${r.note}` : ""}
                    </span>
                  </div>
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => void onRevokeRule(r.id)}
                  >
                    Revoke
                  </button>
                </div>
              ))}
            </div>
          </section>
        )}

        {groupedHistory.length > 0 && (
          <section className="act-section">
            <div className="act-section-head">
              <span className="act-section-title">Recent decisions</span>
              <span className="act-section-meta">Click a row to open thread</span>
            </div>
            <div className="act-compact-list">
              {groupedHistory.map((group) => {
                const timeRange = formatDecisionTimeRange(group.earliestMs, group.latestMs);
                const statusLabel = formatStatusLabel(group.status);
                const statusClass =
                  group.status === "approved"
                    ? "is-approved"
                    : group.status === "rejected"
                      ? "is-rejected"
                      : "is-expired";
                const dotTone =
                  group.status === "approved"
                    ? "sf-tone-ok"
                    : group.status === "rejected"
                      ? "sf-tone-err"
                      : "sf-tone-idle";

                const rowContent = (
                  <>
                    <div className="act-decision-left">
                      <span className={`sf-status-dot ${dotTone}`} aria-hidden="true" />
                      <span className="act-decision-tool" title={group.tool_name}>
                        {group.tool_name}
                      </span>
                      {group.count > 1 && (
                        <span className="act-decision-count">(×{group.count})</span>
                      )}
                      <span className="act-decision-sep" aria-hidden="true">
                        ·
                      </span>
                      <span className="act-decision-agent" title={group.agent_id}>
                        {group.agent_id}
                      </span>
                      <span className="act-decision-sep" aria-hidden="true">
                        ·
                      </span>
                      <span className={`act-decision-status ${statusClass}`}>
                        {statusLabel}
                      </span>
                    </div>

                    <div className="act-decision-right">
                      {timeRange && <span className="act-decision-time">{timeRange}</span>}
                      {onOpenThread && group.thread_id && (
                        <span className="act-decision-chevron" aria-hidden="true">
                          ›
                        </span>
                      )}
                    </div>
                  </>
                );

                if (onOpenThread && group.thread_id) {
                  return (
                    <button
                      key={group.key}
                      type="button"
                      className="act-decision-row is-clickable"
                      title={`Open thread for ${group.tool_name}`}
                      onClick={() => onOpenThread(group.thread_id)}
                    >
                      {rowContent}
                    </button>
                  );
                }

                return (
                  <div key={group.key} className="act-decision-row">
                    {rowContent}
                  </div>
                );
              })}
            </div>
          </section>
        )}
      </div>
    );
  }

  return (
    <section className="panel-section">
      <div className="section-label">APPROVAL QUEUE ({pending.length})</div>
      {pending.length === 0 ? (
        <div className="empty-hint">No gated actions awaiting approval.</div>
      ) : (
        <div className="stack">
          {pending.map((item) => (
            <ApprovalCard
              key={item.id}
              item={item}
              variant="compact"
              onDecide={onDecide}
              onJumpToThread={onOpenThread}
            />
          ))}
        </div>
      )}

      {rules.length > 0 && (
        <div className="rules-block">
          <div className="section-label">STANDING RULES ({rules.length})</div>
          <div className="stack">
            {rules.map((r) => (
              <div key={r.id} className="rule-row">
                <div>
                  <div className="tool-tag">{r.tool_pattern || r.tool_name || "*"}</div>
                  <div className="muted">
                    {r.agent_id || "all"}
                    {r.expires_at ? ` · expires ${new Date(r.expires_at).toLocaleTimeString()}` : ""}
                  </div>
                </div>
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  onClick={() => void onRevokeRule(r.id)}
                >
                  Revoke
                </button>
              </div>
            ))}
          </div>
        </div>
      )}
    </section>
  );
};
