import React from "react";
import type { ThreadUsageResponse } from "../types/jarvis";
import {
  formatCompactNumber,
  formatCredits,
  formatExactTokens,
  formatPremiumRequests,
  getBillingModeLabel,
  getCacheHitPercent,
  getContextFillPercent,
  getContextTone,
  getCreditBadgeText,
} from "../lib/usage";

interface ThreadUsagePillProps {
  usage: ThreadUsageResponse | null;
  open: boolean;
  onToggle: () => void;
}

export const ThreadUsagePill: React.FC<ThreadUsagePillProps> = ({
  usage,
  open,
  onToggle,
}) => {
  const summary = usage?.summary ?? null;
  const context = usage?.context ?? null;
  const hasUsage = Boolean(summary && summary.calls > 0);
  const ctxPct = getContextFillPercent(context);
  const hasContext = ctxPct !== null && context !== null;

  if (!hasUsage && !hasContext) {
    return null;
  }

  const tone = getContextTone(ctxPct);
  const creditBadge = getCreditBadgeText(summary);
  const billingLabel = getBillingModeLabel(summary);
  const cacheHitPct = getCacheHitPercent(summary);

  // Circular SVG context ring geometry (14x14, r=5.2 -> circumference ≈ 32.67)
  const radius = 5.2;
  const circumference = 2 * Math.PI * radius;
  const dashOffset =
    ctxPct !== null ? circumference * (1 - Math.min(100, Math.max(0, ctxPct)) / 100) : circumference;

  const pillTooltipParts: string[] = [];
  if (hasContext && context) {
    pillTooltipParts.push(
      `Context: ${formatExactTokens(context.current_tokens)} / ${formatExactTokens(context.token_limit)} (${ctxPct}%)`
    );
  }
  if (hasUsage && summary) {
    pillTooltipParts.push(
      `Consumed: ${formatExactTokens(summary.total_tokens)} tokens (${summary.calls} call${summary.calls === 1 ? "" : "s"})`
    );
    if (creditBadge) {
      pillTooltipParts.push(`Credits: ${creditBadge}`);
    }
  }

  return (
    <div className="mc-pop-wrap">
      <button
        type="button"
        className={`mc-ctrl-pill mc-usage-pill ${
          tone === "danger" ? "tone-danger" : tone === "warn" ? "tone-warn" : ""
        } ${open ? "open" : ""}`}
        title={pillTooltipParts.join(" · ")}
        aria-label="Inspect thread context and token usage"
        aria-expanded={open}
        onClick={onToggle}
      >
        {hasContext ? (
          <svg
            className="mc-ctx-ring"
            width="14"
            height="14"
            viewBox="0 0 14 14"
            aria-hidden="true"
          >
            <circle
              className="mc-ctx-ring-track"
              cx="7"
              cy="7"
              r={radius}
              fill="none"
              strokeWidth="1.8"
            />
            <circle
              className={`mc-ctx-ring-fill tone-${tone}`}
              cx="7"
              cy="7"
              r={radius}
              fill="none"
              strokeWidth="1.8"
              strokeLinecap="round"
              strokeDasharray={circumference}
              strokeDashoffset={dashOffset}
              transform="rotate(-90 7 7)"
            />
          </svg>
        ) : (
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
            <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
          </svg>
        )}

        <span className="mc-usage-pill-text">
          {hasContext && <span>{ctxPct}%</span>}
          {hasContext && hasUsage && <span className="mc-usage-dot">·</span>}
          {hasUsage && summary && (
            <span>{formatCompactNumber(summary.total_tokens)} tok</span>
          )}
          {creditBadge && (
            <>
              <span className="mc-usage-dot">·</span>
              <span className="mc-usage-credit-pill">{creditBadge}</span>
            </>
          )}
        </span>
      </button>

      {open && (
        <div
          className="mc-popover mc-popover-right mc-usage-popover"
          role="dialog"
          aria-label="Session token and credit usage"
        >
          {hasContext && context && (
            <div className="mc-usage-section">
              <div className="mc-popover-title">
                <span>Context window</span>
                <span className={`mc-popover-meta tone-${tone}`}>
                  {formatCompactNumber(context.current_tokens)} /{" "}
                  {formatCompactNumber(context.token_limit)} ({ctxPct}%)
                </span>
              </div>

              <div className="mc-usage-bar-track" aria-hidden="true">
                <div
                  className={`mc-usage-bar-fill tone-${tone}`}
                  style={{ width: `${Math.min(100, Math.max(2, ctxPct ?? 0))}%` }}
                />
              </div>

              {(typeof context.system_tokens === "number" ||
                typeof context.conversation_tokens === "number" ||
                typeof context.tool_definitions_tokens === "number") && (
                <div className="mc-usage-subrow">
                  {typeof context.system_tokens === "number" && (
                    <span>Sys {formatCompactNumber(context.system_tokens)}</span>
                  )}
                  {typeof context.conversation_tokens === "number" && (
                    <span>Msgs {formatCompactNumber(context.conversation_tokens)}</span>
                  )}
                  {typeof context.tool_definitions_tokens === "number" && (
                    <span>Tools {formatCompactNumber(context.tool_definitions_tokens)}</span>
                  )}
                </div>
              )}
            </div>
          )}

          {hasUsage && summary && (
            <div className="mc-usage-section">
              <div className="mc-popover-title">
                <span>Thread usage</span>
                {billingLabel && <span className="mc-popover-meta">{billingLabel}</span>}
              </div>

              <div className="mc-usage-grid">
                <div className="mc-usage-row">
                  <span className="mc-usage-label">Total tokens</span>
                  <span className="mc-usage-val">
                    {formatExactTokens(summary.total_tokens)}
                    <span className="mc-usage-muted">
                      {" "}
                      ({summary.calls} {summary.calls === 1 ? "call" : "calls"})
                    </span>
                  </span>
                </div>

                <div className="mc-usage-row">
                  <span className="mc-usage-label">Input / Output</span>
                  <span className="mc-usage-val">
                    {formatCompactNumber(summary.input_tokens)} in ·{" "}
                    {formatCompactNumber(summary.output_tokens)} out
                  </span>
                </div>

                {summary.cache_read_tokens > 0 && (
                  <div className="mc-usage-row">
                    <span className="mc-usage-label">Prompt cache</span>
                    <span className="mc-usage-val">
                      {formatCompactNumber(summary.cache_read_tokens)} read
                      {cacheHitPct !== null && (
                        <span className="mc-usage-ok"> ({cacheHitPct}%)</span>
                      )}
                      {summary.cache_write_tokens > 0 && (
                        <span className="mc-usage-muted">
                          {" "}
                          · {formatCompactNumber(summary.cache_write_tokens)} wr
                        </span>
                      )}
                    </span>
                  </div>
                )}

                {summary.reasoning_tokens > 0 && (
                  <div className="mc-usage-row">
                    <span className="mc-usage-label">Reasoning</span>
                    <span className="mc-usage-val">
                      {formatCompactNumber(summary.reasoning_tokens)} tok
                    </span>
                  </div>
                )}

                {(summary.subagent_calls ?? 0) > 0 && (
                  <div className="mc-usage-row">
                    <span className="mc-usage-label">Subagents</span>
                    <span className="mc-usage-val">
                      {formatCompactNumber(summary.subagent_tokens ?? 0)} tok
                      <span className="mc-usage-muted">
                        {" "}
                        ({summary.subagent_calls}{" "}
                        {summary.subagent_calls === 1 ? "call" : "calls"})
                      </span>
                    </span>
                  </div>
                )}

                {typeof summary.ai_credits === "number" && (
                  <div className="mc-usage-row mc-usage-highlight">
                    <span className="mc-usage-label">AI credits</span>
                    <span className="mc-usage-val">
                      {formatCredits(summary.ai_credits)}
                      {summary.ai_credits_status === "partial" && (
                        <span className="mc-usage-muted"> (partial)</span>
                      )}
                    </span>
                  </div>
                )}

                {typeof summary.premium_requests === "number" &&
                  (summary.has_copilot || summary.premium_requests > 0) && (
                    <div className="mc-usage-row mc-usage-highlight">
                      <span className="mc-usage-label">Premium requests</span>
                      <span className="mc-usage-val">
                        {formatPremiumRequests(summary.premium_requests)}
                      </span>
                    </div>
                  )}
              </div>

              {summary.by_model && summary.by_model.length > 0 && (
                <div className="mc-usage-models">
                  <div className="mc-pop-section-label">By model</div>
                  {summary.by_model.map((m) => {
                    const mCredit =
                      typeof m.ai_credits === "number"
                        ? formatCredits(m.ai_credits)
                        : typeof m.premium_requests === "number" &&
                            (!m.is_byok || m.premium_requests > 0)
                          ? formatPremiumRequests(m.premium_requests)
                          : null;
                    return (
                      <div
                        key={`${m.model}-${m.is_byok ? "byok" : "copilot"}`}
                        className="mc-usage-model-row"
                      >
                        <div className="mc-usage-model-name truncate" title={m.model}>
                          <span className="truncate">{m.model}</span>
                          {m.is_byok && <span className="mc-usage-byok-tag">BYOK</span>}
                        </div>
                        <div className="mc-usage-model-stats">
                          <span>{formatCompactNumber(m.total_tokens)} tok</span>
                          {mCredit && (
                            <>
                              <span className="mc-usage-dot">·</span>
                              <span className="mc-usage-credit-pill">{mCredit}</span>
                            </>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
};
