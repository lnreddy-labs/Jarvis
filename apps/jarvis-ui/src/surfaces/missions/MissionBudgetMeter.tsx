import React from "react";
import { formatCompactNumber } from "../../lib/usage";
import type {
  BudgetBreachInfo,
  MissionBudget,
  MissionStatus,
  MissionUsageSnapshot,
} from "../../types/jarvis";

export function formatMissionStatusLabel(status: MissionStatus | string): string {
  switch (status) {
    case "queued":
      return "Queued";
    case "running":
      return "Running";
    case "waiting_approval":
      return "Waiting Approval";
    case "waiting_input":
      return "Waiting Input";
    case "paused_budget":
      return "Paused (Budget)";
    case "interrupted":
      return "Interrupted";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
    case "canceled":
      return "Canceled";
    default:
      return status;
  }
}

export function missionStatusTone(
  status: MissionStatus | string
): "live" | "warn" | "err" | "ok" | "idle" {
  switch (status) {
    case "running":
      return "live";
    case "waiting_approval":
    case "waiting_input":
    case "paused_budget":
    case "interrupted":
      return "warn";
    case "failed":
      return "err";
    case "completed":
      return "ok";
    default:
      return "idle";
  }
}

export const MissionStatusBadge: React.FC<{ status: MissionStatus | string }> = ({ status }) => {
  const tone = missionStatusTone(status);
  return (
    <span className={`sf-status-pill sf-tone-${tone}`}>
      <span className={`sf-status-dot sf-tone-${tone}`} aria-hidden="true" />
      <span>{formatMissionStatusLabel(status)}</span>
    </span>
  );
};

function formatElapsedSecs(ms: number): string {
  const safeMs = typeof ms === "number" && Number.isFinite(ms) ? ms : 0;
  const secs = Math.max(0, Math.round(safeMs / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  if (mins < 60) return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  const hrs = Math.floor(mins / 60);
  return `${hrs}h ${mins % 60}m`;
}

function formatLimitSecs(secs: number): string {
  if (typeof secs !== "number" || !Number.isFinite(secs) || secs <= 0) return "0s";
  if (secs < 60) return `${secs}s`;
  const mins = Math.round(secs / 60);
  if (mins < 60) return `${mins}m`;
  const hrs = (secs / 3600).toFixed(1).replace(/\.0$/, "");
  return `${hrs}h`;
}

interface GaugeItem {
  key: string;
  label: string;
  usedText: string;
  limitText: string;
  pct: number;
  tone: "ok" | "warn" | "err";
}

function buildGauges(
  budget: MissionBudget,
  usage: MissionUsageSnapshot,
  breach?: BudgetBreachInfo | null
): GaugeItem[] {
  const warnPct = budget.warn_threshold_pct ?? 80;
  const items: GaugeItem[] = [];

  const push = (
    key: string,
    label: string,
    used: number,
    limit: number | null | undefined,
    usedText: string,
    limitText: string,
    breachDim: string
  ) => {
    if (typeof limit !== "number" || !Number.isFinite(limit) || limit <= 0) return;
    const safeUsed = typeof used === "number" && Number.isFinite(used) ? Math.max(0, used) : 0;
    const rawPct = Math.round((safeUsed / limit) * 100);
    const pct = Math.max(0, Math.min(100, rawPct));
    const breached = breach?.dimension === breachDim || rawPct >= 100;
    const tone: "ok" | "warn" | "err" = breached ? "err" : rawPct >= warnPct ? "warn" : "ok";
    items.push({ key, label, usedText, limitText, pct, tone });
  };

  push(
    "tokens",
    "Tokens",
    usage.total_tokens,
    budget.max_tokens,
    formatCompactNumber(usage.total_tokens),
    budget.max_tokens ? formatCompactNumber(budget.max_tokens) : "∞",
    "tokens"
  );
  push(
    "tools",
    "Tool Calls",
    usage.tool_calls,
    budget.max_tool_calls,
    String(usage.tool_calls),
    budget.max_tool_calls ? String(budget.max_tool_calls) : "∞",
    "tool_calls"
  );
  push(
    "wall",
    "Active Time",
    usage.elapsed_active_ms / 1000,
    budget.max_wall_clock_secs,
    formatElapsedSecs(usage.elapsed_active_ms),
    budget.max_wall_clock_secs ? formatLimitSecs(budget.max_wall_clock_secs) : "∞",
    "wall_clock_secs"
  );
  if (budget.max_ai_credits && budget.max_ai_credits > 0 && usage.ai_credits != null) {
    push(
      "credits",
      "AI Credits",
      usage.ai_credits,
      budget.max_ai_credits,
      usage.ai_credits.toFixed(2),
      budget.max_ai_credits.toFixed(2),
      "ai_credits"
    );
  }
  if (
    budget.max_premium_requests &&
    budget.max_premium_requests > 0 &&
    usage.premium_requests != null
  ) {
    push(
      "prem",
      "Premium Reqs",
      usage.premium_requests,
      budget.max_premium_requests,
      usage.premium_requests.toFixed(1),
      budget.max_premium_requests.toFixed(1),
      "premium_requests"
    );
  }

  return items;
}

export interface MissionBudgetMeterProps {
  budget: MissionBudget;
  usage: MissionUsageSnapshot;
  breach?: BudgetBreachInfo | null;
  compact?: boolean;
  /** Ultra-compact 1-line inline meter bar for Mission header */
  inline?: boolean;
  /** Optional inline action button (e.g. "Adjust") rendered at the right of the inline bar */
  action?: React.ReactNode;
}

function formatInlineGaugeSegment(g: GaugeItem): string {
  switch (g.key) {
    case "tokens":
      return `${g.usedText} / ${g.limitText} tok`;
    case "tools":
      return `${g.usedText}/${g.limitText} tools`;
    case "wall":
      return `${g.usedText}/${g.limitText}`;
    case "credits":
      return `${g.usedText}/${g.limitText} cr`;
    case "prem":
      return `${g.usedText}/${g.limitText} prem`;
    default:
      return `${g.usedText}/${g.limitText}`;
  }
}

export const MissionBudgetMeter: React.FC<MissionBudgetMeterProps> = ({
  budget,
  usage,
  breach,
  compact = false,
  inline = false,
  action,
}) => {
  const gauges = buildGauges(budget, usage, breach);
  if (gauges.length === 0) return null;

  if (inline) {
    const top = [...gauges].sort((a, b) => b.pct - a.pct)[0];
    const tooltip = gauges
      .map((g) => `${g.label}: ${g.usedText} / ${g.limitText} (${g.pct}%)`)
      .join(" · ");

    return (
      <div className={`cm-budget-inline sf-tone-${top.tone}`} title={tooltip}>
        <div className="cm-budget-inline-track" aria-hidden="true">
          <div
            className={`sf-budget-fill sf-tone-${top.tone}`}
            style={{ width: `${Math.max(4, top.pct)}%` }}
          />
        </div>
        <div className="cm-budget-inline-metrics">
          {gauges.map((g, idx) => (
            <React.Fragment key={g.key}>
              {idx > 0 && (
                <span className="cm-budget-inline-sep" aria-hidden="true">
                  ·
                </span>
              )}
              <span
                className={`cm-budget-inline-seg ${
                  g.tone !== "ok" ? `sf-tone-${g.tone}` : ""
                }`}
              >
                {formatInlineGaugeSegment(g)}
              </span>
            </React.Fragment>
          ))}
        </div>
        {action && <div className="cm-budget-inline-action">{action}</div>}
      </div>
    );
  }

  if (compact) {
    // Show highest utilization bar compactly
    const top = [...gauges].sort((a, b) => b.pct - a.pct)[0];
    return (
      <div
        className="sf-budget-compact"
        title={gauges.map((g) => `${g.label}: ${g.usedText}/${g.limitText}`).join(" · ")}
      >
        <div className="sf-budget-compact-meta">
          <span className="sf-budget-compact-summary truncate">
            {formatCompactNumber(usage.total_tokens)} tok · {usage.tool_calls} tools ·{" "}
            {formatElapsedSecs(usage.elapsed_active_ms)}
          </span>
          <span className={`sf-budget-pct sf-tone-${top.tone}`}>{top.pct}%</span>
        </div>
        <div className="sf-budget-track">
          <div
            className={`sf-budget-fill sf-tone-${top.tone}`}
            style={{ width: `${Math.max(3, top.pct)}%` }}
          />
        </div>
      </div>
    );
  }

  return (
    <div className="sf-budget-grid">
      {gauges.map((g) => (
        <div key={g.key} className={`sf-budget-card sf-tone-${g.tone}`}>
          <div className="sf-budget-card-top">
            <span className="sf-budget-label">{g.label}</span>
            <span className="sf-budget-val">
              {g.usedText} / {g.limitText}
            </span>
          </div>
          <div className="sf-budget-track">
            <div
              className={`sf-budget-fill sf-tone-${g.tone}`}
              style={{ width: `${Math.max(2, g.pct)}%` }}
            />
          </div>
        </div>
      ))}
    </div>
  );
};
