import React, { useCallback, useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../lib/client";
import {
  formatCompactNumber,
  formatCredits,
  formatExactTokens,
  formatPremiumRequests,
  formatTokens,
  getBillingModeLabel,
  getCacheHitPercent,
  getCreditBadgeText,
} from "../lib/usage";
import type {
  AccountQuotaResponse,
  AccountQuotaSnapshotRecord,
  GlobalUsageResponse,
  UsageRange,
} from "../types/jarvis";
import { selectBudgetsEnabled, useSettingsStore } from "../state/settingsStore";

interface UsageDashboardProps {
  quota: AccountQuotaResponse | null;
  onQuotaUpdated: (next: AccountQuotaResponse) => void;
  onOpenThread: (threadId: string) => void;
  onOpenMission?: (missionId: string) => void;
  onOpenSettings: () => void;
}

const RANGE_OPTIONS: Array<{ value: UsageRange; label: string }> = [
  { value: "today", label: "Today" },
  { value: "7d", label: "7 Days" },
  { value: "30d", label: "30 Days" },
  { value: "all", label: "All Time" },
];

function formatShortDate(isoDate: string): string {
  const parts = isoDate.split("-");
  if (parts.length !== 3) return isoDate;
  const d = new Date(Number(parts[0]), Number(parts[1]) - 1, Number(parts[2]));
  if (Number.isNaN(d.getTime())) return isoDate;
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function formatResetDate(iso?: string | null): string | null {
  if (!iso) return null;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function formatLastUsed(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  const now = new Date();
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  return sameDay
    ? d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString([], { month: "short", day: "numeric" });
}

function quotaTone(snap: AccountQuotaSnapshotRecord): "normal" | "warn" | "danger" {
  if (snap.is_unlimited) return "normal";
  if (snap.remaining_percentage <= 10) return "danger";
  if (snap.remaining_percentage <= 25) return "warn";
  return "normal";
}

function formatOptionalCredit(
  aiCredits?: number | null,
  premiumRequests?: number | null,
  isByok?: boolean
): string | null {
  if (typeof aiCredits === "number" && Number.isFinite(aiCredits)) {
    return formatCredits(aiCredits);
  }
  if (
    typeof premiumRequests === "number" &&
    Number.isFinite(premiumRequests) &&
    (!isByok || premiumRequests > 0)
  ) {
    return formatPremiumRequests(premiumRequests);
  }
  return null;
}

export const UsageDashboard: React.FC<UsageDashboardProps> = ({
  quota,
  onQuotaUpdated,
  onOpenThread,
  onOpenMission,
  onOpenSettings,
}) => {
  const [range, setRange] = useState<UsageRange>("7d");
  const budgetsEnabled = useSettingsStore(selectBudgetsEnabled);
  const [data, setData] = useState<GlobalUsageResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshingQuota, setRefreshingQuota] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadUsage = useCallback(async (targetRange: UsageRange) => {
    setLoading(true);
    setError(null);
    try {
      const resp = await jarvisClient.getGlobalUsage(targetRange);
      setData(resp);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load usage metrics.");
    } finally {
      setLoading(false);
    }
  }, []);

  const handleRefreshQuota = useCallback(async () => {
    setRefreshingQuota(true);
    try {
      const fresh = await jarvisClient.getAccountQuota(true);
      onQuotaUpdated(fresh);
    } catch {
      // ignore transient error; existing quota remains visible
    } finally {
      setRefreshingQuota(false);
    }
  }, [onQuotaUpdated]);

  useEffect(() => {
    void loadUsage(range);
  }, [range, loadUsage]);

  const summary = data?.summary ?? null;
  const cacheHitPct = getCacheHitPercent(summary);
  const creditBadge = getCreditBadgeText(summary);
  const billingLabel = getBillingModeLabel(summary);

  const maxDayTokens = useMemo(() => {
    if (!data || data.by_day.length === 0) return 0;
    return Math.max(...data.by_day.map((d) => d.total_tokens), 0);
  }, [data]);

  const maxAgentTokens = useMemo(() => {
    if (!data || data.by_agent.length === 0) return 0;
    return Math.max(...data.by_agent.map((a) => a.total_tokens), 0);
  }, [data]);

  return (
    <div className="workspace-view usage-dashboard-view">
      <div className="view-header view-header-row">
        <div>
          <h2>Usage &amp; Quota</h2>
          <p className="muted">
            Track token consumption, prompt cache savings, Copilot credits &amp; plan quota across
            chats, automations, and models.
          </p>
        </div>

        <div className="usage-header-controls">
          <div className="segmented-mini" role="tablist" aria-label="Usage date range">
            {RANGE_OPTIONS.map((opt) => (
              <button
                key={opt.value}
                type="button"
                role="tab"
                aria-selected={range === opt.value}
                className={`seg-btn ${range === opt.value ? "active" : ""}`}
                onClick={() => setRange(opt.value)}
              >
                {opt.label}
              </button>
            ))}
          </div>

          <button
            type="button"
            className="btn-secondary btn-xs-pad"
            disabled={loading}
            onClick={() => {
              void loadUsage(range);
              void handleRefreshQuota();
            }}
          >
            {loading || refreshingQuota ? "Refreshing…" : "Refresh"}
          </button>
        </div>
      </div>

      {/* Native GitHub Copilot Account Quota Section */}
      <section className="usage-quota-panel" aria-label="Account Quota">
        <div className="usage-panel-head">
          <div className="usage-panel-title-wrap">
            <span className="section-label" style={{ marginBottom: 0 }}>
              COPILOT ACCOUNT QUOTA
            </span>
            {quota?.mode && (
              <span className={`usage-mode-badge mode-${quota.mode}`}>
                {quota.mode === "github"
                  ? "Native GitHub Copilot"
                  : quota.mode === "byok"
                    ? "BYOK Mode"
                    : quota.mode === "mock"
                      ? "Mock Mode"
                      : "Unavailable"}
              </span>
            )}
          </div>
          <div className="btn-row">
            {quota?.mode === "byok" && (
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={onOpenSettings}
              >
                Model Settings
              </button>
            )}
            {quota?.mode !== "byok" && (
              <button
                type="button"
                className="btn-ghost btn-xs"
                disabled={refreshingQuota}
                onClick={() => void handleRefreshQuota()}
              >
                {refreshingQuota ? "Checking…" : "Refresh Quota"}
              </button>
            )}
          </div>
        </div>

        {quota?.available && quota.snapshots.length > 0 ? (
          <div className="usage-quota-grid">
            {quota.snapshots.map((snap) => {
              const tone = quotaTone(snap);
              const pct = snap.is_unlimited
                ? 100
                : Math.max(0, Math.min(100, Math.round(snap.remaining_percentage)));
              const resetStr = formatResetDate(snap.reset_date);
              return (
                <div key={snap.key} className={`usage-quota-card tone-${tone}`}>
                  <div className="usage-quota-card-top">
                    <span className="usage-quota-name">{snap.label}</span>
                    <span className={`usage-quota-pct tone-${tone}`}>
                      {snap.is_unlimited ? "Unlimited" : `${pct}% left`}
                    </span>
                  </div>
                  <div className="mc-usage-bar-track">
                    <div
                      className={`mc-usage-bar-fill tone-${tone}`}
                      style={{ width: `${snap.is_unlimited ? 100 : Math.max(2, pct)}%` }}
                    />
                  </div>
                  <div className="usage-quota-meta">
                    <span>
                      {snap.is_unlimited
                        ? `${Math.round(snap.used_requests).toLocaleString()} used`
                        : `${Math.round(snap.used_requests).toLocaleString()} / ${Math.round(
                            snap.entitlement_requests
                          ).toLocaleString()} used`}
                    </span>
                    {snap.overage > 0 && (
                      <span className="usage-overage-tag">
                        +{Math.round(snap.overage)} overage
                      </span>
                    )}
                    {resetStr && <span>Resets {resetStr}</span>}
                  </div>
                </div>
              );
            })}
          </div>
        ) : (
          <div className="usage-quota-note">
            {quota?.note ||
              "Account quota snapshots appear here when running in Native GitHub Copilot mode."}
          </div>
        )}
      </section>

      {error && <div className="feedback-banner feedback-err">{error}</div>}

      {/* Top KPI Cards */}
      <div className="usage-kpi-grid">
        <div
          className="usage-kpi-card"
          title={summary ? `Exact total: ${formatExactTokens(summary.total_tokens)} tokens` : undefined}
        >
          <span className="usage-kpi-label">TOTAL TOKENS</span>
          <span className="usage-kpi-value">
            {summary && summary.calls > 0 ? formatCompactNumber(summary.total_tokens) : "0"}
          </span>
          <span className="usage-kpi-sub">
            {summary && summary.calls > 0
              ? `${formatCompactNumber(summary.input_tokens)} in · ${formatCompactNumber(
                  summary.output_tokens
                )} out`
              : "No recorded calls in this range"}
          </span>
        </div>

        <div className="usage-kpi-card">
          <span className="usage-kpi-label">PROMPT CACHE</span>
          <span className="usage-kpi-value">
            {cacheHitPct !== null ? `${cacheHitPct}%` : "—"}
          </span>
          <span className="usage-kpi-sub">
            {summary && summary.cache_read_tokens > 0
              ? `${formatCompactNumber(summary.cache_read_tokens)} cached read`
              : "No cached reads reported"}
          </span>
        </div>

        <div className="usage-kpi-card">
          <span className="usage-kpi-label">ACTIVITY</span>
          <span className="usage-kpi-value">
            {data ? `${data.runs} ${data.runs === 1 ? "run" : "runs"}` : "0 runs"}
          </span>
          <span className="usage-kpi-sub">
            {summary ? `${summary.calls} API calls` : "0 calls"}
            {data ? ` · ${data.active_threads} threads` : ""}
          </span>
        </div>

        <div className="usage-kpi-card">
          <span className="usage-kpi-label">
            {creditBadge ? "COPILOT CREDITS" : "BILLING MODE"}
          </span>
          <span className="usage-kpi-value is-accent">
            {creditBadge ??
              (summary?.has_byok && !summary?.has_copilot
                ? "BYOK"
                : summary?.has_copilot
                  ? "Copilot"
                  : "—")}
          </span>
          <span className="usage-kpi-sub">
            {billingLabel ?? "Token-metered"}
            {summary && summary.reasoning_tokens > 0
              ? ` · ${formatCompactNumber(summary.reasoning_tokens)} reasoning`
              : ""}
          </span>
        </div>
      </div>

      {/* Daily Consumption Bar Chart */}
      {data && data.by_day.length > 0 && (
        <section className="usage-card-panel">
          <div className="usage-panel-head">
            <span className="section-label" style={{ marginBottom: 0 }}>
              DAILY TOKEN CONSUMPTION
            </span>
            <span className="muted" style={{ fontSize: 11 }}>
              Peak: {maxDayTokens > 0 ? formatTokens(maxDayTokens) : "0 tok"}
            </span>
          </div>

          <div className="usage-chart" role="img" aria-label="Daily token usage chart">
            {data.by_day.map((day, idx) => {
              const heightPct =
                maxDayTokens > 0 && day.total_tokens > 0
                  ? Math.max(6, Math.round((day.total_tokens / maxDayTokens) * 100))
                  : 0;
              const dayCredit = formatOptionalCredit(day.ai_credits, day.premium_requests);
              const showLabel =
                data.by_day.length <= 10 ||
                idx === 0 ||
                idx === data.by_day.length - 1 ||
                idx % Math.ceil(data.by_day.length / 7) === 0;
              return (
                <div
                  key={day.date}
                  className="usage-chart-col"
                  title={`${formatShortDate(day.date)}: ${formatExactTokens(day.total_tokens)} tokens (${day.calls} call${day.calls === 1 ? "" : "s"})${
                    dayCredit ? ` · ${dayCredit}` : ""
                  }`}
                >
                  <div className="usage-chart-bar-wrap">
                    <div
                      className={`usage-chart-bar ${day.total_tokens === 0 ? "is-empty" : ""}`}
                      style={{ height: `${heightPct}%` }}
                    />
                  </div>
                  <span className="usage-chart-label">
                    {showLabel ? formatShortDate(day.date) : ""}
                  </span>
                </div>
              );
            })}
          </div>
        </section>
      )}

      {/* Breakdown by Agent / Automation + By Model */}
      <div className="usage-two-col">
        <section className="usage-card-panel">
          <div className="usage-panel-head">
            <span className="section-label" style={{ marginBottom: 0 }}>
              BY AGENT &amp; AUTOMATION
            </span>
            <span className="muted" style={{ fontSize: 11 }}>
              {data?.by_agent.length ?? 0} active
            </span>
          </div>

          {data && data.by_agent.length > 0 ? (
            <div className="usage-breakdown-list">
              {data.by_agent.map((ag) => {
                const sharePct =
                  maxAgentTokens > 0
                    ? Math.max(4, Math.round((ag.total_tokens / maxAgentTokens) * 100))
                    : 0;
                const credit = formatOptionalCredit(ag.ai_credits, ag.premium_requests);
                return (
                  <div key={ag.agent_id} className="usage-breakdown-row">
                    <div className="usage-breakdown-top">
                      <span className="usage-breakdown-name truncate">{ag.agent_name}</span>
                      <span className="usage-breakdown-val">
                        {formatTokens(ag.total_tokens)}
                        {credit && <span className="mc-usage-credit-pill"> · {credit}</span>}
                      </span>
                    </div>
                    <div className="mc-usage-bar-track">
                      <div
                        className="mc-usage-bar-fill tone-normal"
                        style={{ width: `${sharePct}%` }}
                      />
                    </div>
                    <div className="usage-breakdown-sub">
                      <span>
                        {ag.runs} {ag.runs === 1 ? "run" : "runs"} · {ag.calls}{" "}
                        {ag.calls === 1 ? "call" : "calls"}
                      </span>
                      <span>
                        {formatCompactNumber(ag.input_tokens)} in /{" "}
                        {formatCompactNumber(ag.output_tokens)} out
                        {ag.cache_read_tokens > 0
                          ? ` · ${formatCompactNumber(ag.cache_read_tokens)} cached`
                          : ""}
                      </span>
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="empty-hint">No agent usage recorded in this window.</div>
          )}
        </section>

        <section className="usage-card-panel">
          <div className="usage-panel-head">
            <span className="section-label" style={{ marginBottom: 0 }}>
              BY MODEL
            </span>
            <span className="muted" style={{ fontSize: 11 }}>
              {summary?.by_model?.length ?? 0} model{(summary?.by_model?.length ?? 0) === 1 ? "" : "s"}
            </span>
          </div>

          {summary && summary.by_model && summary.by_model.length > 0 ? (
            <div className="usage-breakdown-list">
              {summary.by_model.map((m) => {
                const credit = formatOptionalCredit(m.ai_credits, m.premium_requests, m.is_byok);
                const sharePct =
                  summary.total_tokens > 0
                    ? Math.max(4, Math.round((m.total_tokens / summary.total_tokens) * 100))
                    : 0;
                return (
                  <div
                    key={`${m.model}-${m.is_byok ? "byok" : "copilot"}`}
                    className="usage-breakdown-row"
                  >
                    <div className="usage-breakdown-top">
                      <span className="usage-breakdown-name truncate" title={m.model}>
                        <span className="mono-id truncate">{m.model}</span>
                        <span className="mc-usage-byok-tag">
                          {m.is_byok ? "BYOK" : "Copilot"}
                        </span>
                      </span>
                      <span className="usage-breakdown-val">
                        {formatTokens(m.total_tokens)}
                        {credit && <span className="mc-usage-credit-pill"> · {credit}</span>}
                      </span>
                    </div>
                    <div className="mc-usage-bar-track">
                      <div
                        className="mc-usage-bar-fill tone-normal"
                        style={{ width: `${sharePct}%` }}
                      />
                    </div>
                    <div className="usage-breakdown-sub">
                      <span>
                        {m.calls} {m.calls === 1 ? "call" : "calls"}
                      </span>
                      <span>
                        {formatCompactNumber(m.input_tokens)} in /{" "}
                        {formatCompactNumber(m.output_tokens)} out
                        {m.cache_read_tokens > 0
                          ? ` · ${formatCompactNumber(m.cache_read_tokens)} cached`
                          : ""}
                      </span>
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="empty-hint">No model usage recorded in this window.</div>
          )}
        </section>
      </div>

      {/* By Mission & Budget-Pause Telemetry (Phase 2) */}
      {data && data.by_mission && data.by_mission.length > 0 && (
        <section className="usage-card-panel">
          <div className="usage-panel-head">
            <span className="section-label" style={{ marginBottom: 0 }}>
              {budgetsEnabled ? "BY MISSION & BUDGET TELEMETRY" : "BY MISSION"}
            </span>
            <span className="muted" style={{ fontSize: 11 }}>
              {data.by_mission.length} {data.by_mission.length === 1 ? "mission" : "missions"}
            </span>
          </div>

          <div className="usage-threads-list">
            {data.by_mission.map((ms) => {
              const credit = formatOptionalCredit(ms.ai_credits, ms.premium_requests);
              const ts = ms.last_used_at || ms.updated_at || "";
              return (
                <button
                  key={ms.mission_id}
                  type="button"
                  className="usage-thread-row"
                  onClick={() => onOpenMission?.(ms.mission_id)}
                >
                  <div className="usage-thread-main">
                    <span className="usage-thread-title truncate">
                      {ms.title}
                      {budgetsEnabled && ms.budget_paused_count > 0 && (
                        <span className="mission-budget-pause-tag" style={{ marginLeft: 8 }}>
                          {ms.budget_paused_count}× budget paused
                        </span>
                      )}
                    </span>
                    <span className="usage-thread-meta">
                      {ms.owner_agent_id} · {ms.status.replace("_", " ")} · {ms.runs}{" "}
                      {ms.runs === 1 ? "run" : "runs"} · {ms.tool_calls} tools
                      {ts ? ` · ${formatLastUsed(ts)}` : ""}
                    </span>
                  </div>
                  <div className="usage-thread-stats">
                    <span>{formatTokens(ms.total_tokens)}</span>
                    {credit && <span className="mc-usage-credit-pill"> · {credit}</span>}
                    <span className="usage-thread-arrow">↗</span>
                  </div>
                </button>
              );
            })}
          </div>
        </section>
      )}

      {/* Top Threads */}
      <section className="usage-card-panel">
        <div className="usage-panel-head">
          <span className="section-label" style={{ marginBottom: 0 }}>
            TOP THREADS BY CONSUMPTION
          </span>
          <span className="muted" style={{ fontSize: 11 }}>
            Click any thread to open
          </span>
        </div>

        {data && data.top_threads.length > 0 ? (
          <div className="usage-threads-list">
            {data.top_threads.map((th) => {
              const credit = formatOptionalCredit(th.ai_credits, th.premium_requests);
              return (
                <button
                  key={th.thread_id}
                  type="button"
                  className="usage-thread-row"
                  onClick={() => onOpenThread(th.thread_id)}
                >
                  <div className="usage-thread-main">
                    <span className="usage-thread-title truncate">{th.title}</span>
                    <span className="usage-thread-meta">
                      {th.agent_name} · {th.calls} {th.calls === 1 ? "call" : "calls"} ·{" "}
                      {formatLastUsed(th.last_used_at)}
                    </span>
                  </div>
                  <div className="usage-thread-stats">
                    <span>{formatTokens(th.total_tokens)}</span>
                    {credit && <span className="mc-usage-credit-pill"> · {credit}</span>}
                    <span className="usage-thread-arrow">↗</span>
                  </div>
                </button>
              );
            })}
          </div>
        ) : (
          <div className="empty-hint">
            Send a message or run an automation to see per-thread consumption rankings here.
          </div>
        )}
      </section>
    </div>
  );
};
