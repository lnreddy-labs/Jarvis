import React from "react";
import type { ApprovalDecisionPayload } from "../lib/client";
import type { ApprovalRecord, StandingRule } from "../types/jarvis";
import { ApprovalCard } from "./ApprovalCard";

interface ApprovalQueueProps {
  approvals: ApprovalRecord[];
  rules: StandingRule[];
  fullPage?: boolean;
  onDecide: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onRevokeRule: (ruleId: string) => Promise<void>;
  onOpenThread?: (threadId: string) => void;
}

export const ApprovalQueue: React.FC<ApprovalQueueProps> = ({
  approvals,
  rules,
  fullPage = false,
  onDecide,
  onRevokeRule,
  onOpenThread,
}) => {
  const pending = approvals.filter((a) => a.status === "pending");
  const history = approvals.filter((a) => a.status !== "pending").slice(0, 12);

  if (fullPage) {
    return (
      <div className="workspace-view">
        <div className="view-header">
          <div>
            <h2>Global Approval Triage</h2>
            <p className="muted">
              Review, edit JSON parameters, approve once, or grant 24-hour standing rules across all agents.
            </p>
          </div>
        </div>

        <section className="memory-section">
          <div className="section-label">PENDING ACTIONS ({pending.length})</div>
          {pending.length === 0 ? (
            <div className="empty-state-box">
              All clear — no gated actions are waiting for your approval right now.
            </div>
          ) : (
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
          )}
        </section>

        <section className="memory-section">
          <div className="section-label">ACTIVE STANDING RULES ({rules.length})</div>
          {rules.length === 0 ? (
            <div className="empty-hint">
              No standing auto-approval rules active. Use &ldquo;Approve &amp; Allow 24h&rdquo; on any card to create one.
            </div>
          ) : (
            <div className="stack">
              {rules.map((r) => (
                <div key={r.id} className="rule-row">
                  <div>
                    <div className="tool-tag">{r.tool_pattern || r.tool_name || "*"}</div>
                    <div className="muted">
                      {r.agent_id || "all specialists"}
                      {r.expires_at ? ` · expires ${new Date(r.expires_at).toLocaleString()}` : " · no expiry"}
                      {r.note ? ` · ${r.note}` : ""}
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn-ghost"
                    onClick={() => onRevokeRule(r.id)}
                  >
                    Revoke
                  </button>
                </div>
              ))}
            </div>
          )}
        </section>

        {history.length > 0 && (
          <section className="memory-section">
            <div className="section-label">RECENT DECISIONS ({history.length})</div>
            <div className="eval-table">
              {history.map((item) => (
                <div key={item.id} className="eval-row">
                  <div className="eval-row-main">
                    <span className="tool-tag">{item.tool_name}</span>
                    <span>{item.agent_id}</span>
                    <span
                      className={`status-text ${
                        item.status === "approved" ? "status-text-completed" : "status-text-failed"
                      }`}
                    >
                      {item.status}
                    </span>
                    <span className="muted">
                      {item.decided_at ? new Date(item.decided_at).toLocaleTimeString() : ""}
                    </span>
                  </div>
                  {onOpenThread && (
                    <button
                      type="button"
                      className="btn-ghost"
                      onClick={() => onOpenThread(item.thread_id)}
                    >
                      Open Thread
                    </button>
                  )}
                </div>
              ))}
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
                  onClick={() => onRevokeRule(r.id)}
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
