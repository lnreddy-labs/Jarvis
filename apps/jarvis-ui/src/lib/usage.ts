import type { ContextUsageSnapshot, UsageSummary } from "../types/jarvis";

export function formatCompactNumber(n?: number | null): string {
  if (n === undefined || n === null || !Number.isFinite(n)) return "0";
  const abs = Math.abs(n);
  if (abs >= 1_000_000) {
    const val = n / 1_000_000;
    return `${val >= 10 ? val.toFixed(1) : val.toFixed(2)}M`.replace(/\.0+M$/, "M");
  }
  if (abs >= 1_000) {
    const val = n / 1_000;
    if (abs >= 100_000) return `${Math.round(val)}k`;
    return `${val.toFixed(1).replace(/\.0$/, "")}k`;
  }
  return String(Math.round(n));
}

export function formatTokens(n?: number | null): string {
  if (n === undefined || n === null || !Number.isFinite(n)) return "—";
  return `${formatCompactNumber(n)} tok`;
}

export function formatExactTokens(n?: number | null): string {
  if (n === undefined || n === null || !Number.isFinite(n)) return "0";
  return Math.round(n).toLocaleString();
}

export function formatCredits(credits: number): string {
  if (!Number.isFinite(credits) || credits < 0) return "0 cr";
  if (credits === 0) return "0 cr";
  if (credits < 0.01) return "<0.01 cr";
  if (credits < 10) {
    return `${credits.toFixed(2).replace(/\.?0+$/, "")} cr`;
  }
  return `${credits.toFixed(1).replace(/\.0$/, "")} cr`;
}

export function formatPremiumRequests(reqs: number): string {
  if (!Number.isFinite(reqs) || reqs < 0) return "0×";
  if (reqs === 0) return "0× req";
  const formatted =
    reqs < 10
      ? reqs.toFixed(2).replace(/\.?0+$/, "")
      : reqs.toFixed(1).replace(/\.0$/, "");
  return `${formatted}× req`;
}

export function getCreditBadgeText(summary?: UsageSummary | null): string | null {
  if (!summary || summary.calls <= 0) return null;
  if (typeof summary.ai_credits === "number" && Number.isFinite(summary.ai_credits)) {
    const suffix = summary.ai_credits_status === "partial" ? "+" : "";
    return `${formatCredits(summary.ai_credits)}${suffix}`;
  }
  if (
    typeof summary.premium_requests === "number" &&
    Number.isFinite(summary.premium_requests) &&
    (summary.has_copilot || summary.premium_requests > 0)
  ) {
    return formatPremiumRequests(summary.premium_requests);
  }
  return null;
}

export function getContextFillPercent(ctx?: ContextUsageSnapshot | null): number | null {
  if (
    !ctx ||
    typeof ctx.token_limit !== "number" ||
    !Number.isFinite(ctx.token_limit) ||
    ctx.token_limit <= 0 ||
    typeof ctx.current_tokens !== "number" ||
    !Number.isFinite(ctx.current_tokens)
  ) {
    return null;
  }
  const pct = (ctx.current_tokens / ctx.token_limit) * 100;
  if (!Number.isFinite(pct)) return null;
  return Math.max(0, Math.min(100, Math.round(pct)));
}

export function getContextTone(pct: number | null): "normal" | "warn" | "danger" {
  if (pct === null) return "normal";
  if (pct >= 88) return "danger";
  if (pct >= 70) return "warn";
  return "normal";
}

export function getBillingModeLabel(summary?: UsageSummary | null): string | null {
  if (!summary || summary.calls <= 0) return null;
  if (summary.has_copilot && summary.has_byok) return "Copilot + BYOK";
  if (summary.has_byok) return "BYOK · Token-metered";
  if (summary.has_copilot) return "GitHub Copilot";
  return null;
}

export function getCacheHitPercent(summary?: UsageSummary | null): number | null {
  if (!summary || summary.input_tokens <= 0 || summary.cache_read_tokens <= 0) {
    return null;
  }
  return Math.min(100, Math.round((summary.cache_read_tokens / summary.input_tokens) * 100));
}
