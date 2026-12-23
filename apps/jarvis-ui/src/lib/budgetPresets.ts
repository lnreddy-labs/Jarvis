import { formatCompactNumber } from "./usage";
import type { BudgetProfile, MissionBudget, SettingsResponse } from "../types/jarvis";

export type NamedBudgetPreset = Exclude<BudgetProfile, "custom">;

/**
 * Canonical fallback budget presets aligned with `crates/jarvis-core/src/missions.rs`.
 */
export const DEFAULT_BUDGET_PRESETS: Record<NamedBudgetPreset, MissionBudget> = {
  quick: {
    profile: "quick",
    max_tokens: 150_000,
    max_tool_calls: 20,
    max_wall_clock_secs: 300,
    max_workers: 1,
    warn_threshold_pct: 80,
  },
  standard: {
    profile: "standard",
    max_tokens: 500_000,
    max_tool_calls: 60,
    max_wall_clock_secs: 900,
    max_workers: 3,
    warn_threshold_pct: 80,
  },
  deep: {
    profile: "deep",
    max_tokens: 1_500_000,
    max_tool_calls: 180,
    max_wall_clock_secs: 3_600,
    max_workers: 4,
    warn_threshold_pct: 80,
  },
};

export function resolveLiveBudgetPresets(
  settings: SettingsResponse | null
): Record<NamedBudgetPreset, MissionBudget> {
  const incoming = settings?.guardrails?.budget_presets ?? {};
  const defaultBudget = settings?.guardrails?.default_mission_budget;
  return {
    quick: { ...DEFAULT_BUDGET_PRESETS.quick, ...(incoming.quick ?? {}), profile: "quick" },
    standard: {
      ...DEFAULT_BUDGET_PRESETS.standard,
      ...(defaultBudget?.profile === "standard" ? defaultBudget : {}),
      ...(incoming.standard ?? {}),
      profile: "standard",
    },
    deep: { ...DEFAULT_BUDGET_PRESETS.deep, ...(incoming.deep ?? {}), profile: "deep" },
  };
}

export function formatBudgetPresetOption(name: NamedBudgetPreset, b: MissionBudget): string {
  const label = name.charAt(0).toUpperCase() + name.slice(1);
  const parts: string[] = [];
  if (b.max_tokens) parts.push(`${formatCompactNumber(b.max_tokens)} tok`);
  if (b.max_tool_calls) parts.push(`${b.max_tool_calls} tools`);
  if (b.max_wall_clock_secs) parts.push(`${Math.round(b.max_wall_clock_secs / 60)}m`);
  return parts.length > 0 ? `${label} (${parts.join(" · ")})` : label;
}
