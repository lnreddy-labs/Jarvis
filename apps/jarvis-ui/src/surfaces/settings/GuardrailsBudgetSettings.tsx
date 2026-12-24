import React, { useEffect, useState } from "react";
import { DEFAULT_BUDGET_PRESETS, resolveLiveBudgetPresets } from "../../lib/budgetPresets";
import { emitToast } from "../../lib/toast";
import { settingsActions, useSettingsStore } from "../../state/settingsStore";
import type { BudgetPresetsMap, MissionBudget } from "../../types/jarvis";

export const GuardrailsBudgetSettings: React.FC = () => {
  const { settings, saving } = useSettingsStore();
  const [budgetsEnabled, setBudgetsEnabled] = useState(true);
  const [maxConcurrentRuns, setMaxConcurrentRuns] = useState(6);
  const [maxWorkersPerMission, setMaxWorkersPerMission] = useState(3);
  const [idempotencyTtlSecs, setIdempotencyTtlSecs] = useState(86_400);
  const [maxEventHops, setMaxEventHops] = useState(5);
  const [defaultMaxSteps, setDefaultMaxSteps] = useState(12);
  const [approvalTimeoutSecs, setApprovalTimeoutSecs] = useState(900);
  const [defaultProfile, setDefaultProfile] = useState<"quick" | "standard" | "deep">("standard");
  const [presets, setPresets] = useState<Record<"quick" | "standard" | "deep", MissionBudget>>(
    DEFAULT_BUDGET_PRESETS
  );
  const [activePresetTab, setActivePresetTab] = useState<"quick" | "standard" | "deep">("standard");
  const [advancedOpen, setAdvancedOpen] = useState(false);

  useEffect(() => {
    if (!settings) {
      void settingsActions.loadSettings();
      return;
    }
    const g = settings.guardrails;
    setBudgetsEnabled(g.budgets_enabled ?? true);
    setMaxConcurrentRuns(g.max_concurrent_runs ?? 6);
    setMaxWorkersPerMission(g.max_concurrent_workers_per_mission ?? 3);
    setIdempotencyTtlSecs(g.idempotency_ttl_secs ?? 86_400);
    setMaxEventHops(g.max_event_hops ?? 5);
    setDefaultMaxSteps(g.default_max_steps ?? 12);
    setApprovalTimeoutSecs(g.approval_timeout_secs ?? 900);

    const prof = g.default_mission_budget?.profile;
    if (prof === "quick" || prof === "standard" || prof === "deep") {
      setDefaultProfile(prof);
    }

    setPresets(resolveLiveBudgetPresets(settings));
  }, [settings]);

  const updatePresetField = (
    presetKey: "quick" | "standard" | "deep",
    field: keyof MissionBudget,
    rawValue: string
  ) => {
    const num = rawValue.trim() === "" ? null : Number(rawValue);
    setPresets((prev) => ({
      ...prev,
      [presetKey]: {
        ...prev[presetKey],
        [field]: Number.isFinite(num) ? num : null,
      },
    }));
  };

  const handleToggleBudgetsEnabled = async (next: boolean) => {
    setBudgetsEnabled(next);
    try {
      await settingsActions.patchSettings({
        guardrails: { budgets_enabled: next },
      });
      emitToast({
        kind: "ok",
        title: next ? "Mission budgets enabled" : "Mission budgets turned off",
        detail: next
          ? "Budget limits and meters are now active across Jarvis."
          : "All budget caps, warnings, and UI meters are hidden.",
      });
    } catch (err) {
      setBudgetsEnabled(!next);
      emitToast({
        kind: "err",
        title: "Failed to update budget setting",
        detail: err instanceof Error ? err.message : undefined,
      });
    }
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    const budgetPresetsPayload: BudgetPresetsMap = {
      quick: { ...presets.quick, profile: "quick" },
      standard: { ...presets.standard, profile: "standard" },
      deep: { ...presets.deep, profile: "deep" },
    };
    try {
      await settingsActions.patchSettings({
        guardrails: {
          budgets_enabled: budgetsEnabled,
          max_event_hops: maxEventHops,
          default_max_steps: defaultMaxSteps,
          approval_timeout_secs: approvalTimeoutSecs,
          max_concurrent_runs: maxConcurrentRuns,
          max_concurrent_workers_per_mission: maxWorkersPerMission,
          idempotency_ttl_secs: idempotencyTtlSecs,
          default_mission_budget: budgetPresetsPayload[defaultProfile],
          budget_presets: budgetPresetsPayload,
        },
      });
      emitToast({
        kind: "ok",
        title: "Guardrails & mission budgets saved",
        detail: "Applied live to jarvisd.",
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Failed to save guardrails",
        detail: err instanceof Error ? err.message : undefined,
      });
    }
  };

  const curPreset = presets[activePresetTab];
  const profileLabel = defaultProfile.charAt(0).toUpperCase() + defaultProfile.slice(1);
  const summaryMeta = budgetsEnabled
    ? `${profileLabel} · ${maxConcurrentRuns} runs · ${maxWorkersPerMission} workers`
    : `${maxConcurrentRuns} runs · ${maxWorkersPerMission} workers · ${defaultMaxSteps} steps`;

  return (
    <form className="sf-settings-section" onSubmit={(e) => void handleSave(e)}>
      <div className="settings-group">
        <div className="settings-group-label">Mission Budgets &amp; Caps</div>
        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Enable Mission Budgets &amp; Caps</div>
            <div className="settings-row-desc">
              Enforce per-mission token, tool-call, and wall-clock limits and display budget meters
              across Jarvis. Turn off to work freely without budget limits or budget UI.
            </div>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={budgetsEnabled}
            aria-label="Enable mission budgets and caps"
            disabled={saving}
            className={`mcp-switch settings-switch ${budgetsEnabled ? "is-on" : ""}`}
            onClick={() => void handleToggleBudgetsEnabled(!budgetsEnabled)}
          >
            <span className="mcp-switch-thumb" />
          </button>
        </div>
      </div>

      <div className={`calm-disclosure ${advancedOpen ? "is-open" : ""}`}>
        <button
          type="button"
          className="calm-disclosure-trigger"
          aria-expanded={advancedOpen}
          onClick={() => setAdvancedOpen((prev) => !prev)}
        >
          <span className="calm-disclosure-left">
            <span className="calm-disclosure-chevron" aria-hidden="true">
              ▸
            </span>
            <span>Advanced Caps &amp; Presets</span>
          </span>
          <span className="calm-disclosure-summary">{summaryMeta}</span>
        </button>

        {advancedOpen && (
          <div className="calm-disclosure-body">
            <div className="settings-group">
              <div className="settings-group-label">Concurrency &amp; Safety Envelope</div>

              <div className="sf-field-grid">
                <label className="sf-field">
                  <span>Global Concurrent Runs Cap</span>
                  <input
                    type="number"
                    min={1}
                    max={32}
                    className="sf-input"
                    value={maxConcurrentRuns}
                    onChange={(e) => setMaxConcurrentRuns(Number(e.target.value) || 1)}
                  />
                </label>
                <label className="sf-field">
                  <span>Max Workers per Mission</span>
                  <input
                    type="number"
                    min={1}
                    max={16}
                    className="sf-input"
                    value={maxWorkersPerMission}
                    onChange={(e) => setMaxWorkersPerMission(Number(e.target.value) || 1)}
                  />
                </label>
                <label className="sf-field">
                  <span>Idempotency Key TTL (secs)</span>
                  <input
                    type="number"
                    min={60}
                    className="sf-input"
                    value={idempotencyTtlSecs}
                    onChange={(e) => setIdempotencyTtlSecs(Number(e.target.value) || 86400)}
                  />
                </label>
                {budgetsEnabled && (
                  <label className="sf-field">
                    <span>Default Mission Budget Profile</span>
                    <select
                      className="sf-select"
                      value={defaultProfile}
                      onChange={(e) =>
                        setDefaultProfile(e.target.value as "quick" | "standard" | "deep")
                      }
                    >
                      <option value="quick">Quick</option>
                      <option value="standard">Standard (recommended)</option>
                      <option value="deep">Deep</option>
                    </select>
                  </label>
                )}
              </div>
            </div>

            {budgetsEnabled && (
              <div className="settings-group">
                <div className="settings-group-label">Live-Configurable Budget Presets</div>

                <div className="sf-settings-card">
                  <div className="sf-pill-row">
                    {(["quick", "standard", "deep"] as const).map((p) => (
                      <button
                        key={p}
                        type="button"
                        className={`sf-chip-btn ${activePresetTab === p ? "active" : ""}`}
                        onClick={() => setActivePresetTab(p)}
                      >
                        {p.charAt(0).toUpperCase() + p.slice(1)}
                        {defaultProfile === p ? " (default)" : ""}
                      </button>
                    ))}
                  </div>

                  <div className="sf-field-grid-3">
                    <label className="sf-field">
                      <span>Max Tokens</span>
                      <input
                        type="number"
                        min={1000}
                        step={10000}
                        className="sf-input"
                        value={curPreset.max_tokens ?? ""}
                        onChange={(e) =>
                          updatePresetField(activePresetTab, "max_tokens", e.target.value)
                        }
                      />
                    </label>
                    <label className="sf-field">
                      <span>Max Tool Calls</span>
                      <input
                        type="number"
                        min={1}
                        className="sf-input"
                        value={curPreset.max_tool_calls ?? ""}
                        onChange={(e) =>
                          updatePresetField(activePresetTab, "max_tool_calls", e.target.value)
                        }
                      />
                    </label>
                    <label className="sf-field">
                      <span>Active Wall-Clock Cap (secs)</span>
                      <input
                        type="number"
                        min={30}
                        className="sf-input"
                        value={curPreset.max_wall_clock_secs ?? ""}
                        onChange={(e) =>
                          updatePresetField(activePresetTab, "max_wall_clock_secs", e.target.value)
                        }
                      />
                    </label>
                    <label className="sf-field">
                      <span>Preset Max Workers</span>
                      <input
                        type="number"
                        min={1}
                        max={16}
                        className="sf-input"
                        value={curPreset.max_workers ?? ""}
                        onChange={(e) =>
                          updatePresetField(activePresetTab, "max_workers", e.target.value)
                        }
                      />
                    </label>
                    <label className="sf-field">
                      <span>Warning Threshold (%)</span>
                      <input
                        type="number"
                        min={10}
                        max={99}
                        className="sf-input"
                        value={curPreset.warn_threshold_pct ?? 80}
                        onChange={(e) =>
                          updatePresetField(activePresetTab, "warn_threshold_pct", e.target.value)
                        }
                      />
                    </label>
                    <label className="sf-field">
                      <span>Max AI Credits (optional)</span>
                      <input
                        type="number"
                        step="0.5"
                        min={0}
                        className="sf-input"
                        placeholder="Unlimited"
                        value={curPreset.max_ai_credits ?? ""}
                        onChange={(e) =>
                          updatePresetField(activePresetTab, "max_ai_credits", e.target.value)
                        }
                      />
                    </label>
                  </div>
                </div>
              </div>
            )}

            <div className="settings-group">
              <div className="settings-group-label">Run &amp; Event Loop Limits</div>
              <div className="sf-field-grid-3">
                <label className="sf-field">
                  <span>Max Event Hops</span>
                  <input
                    type="number"
                    min={1}
                    max={20}
                    className="sf-input"
                    value={maxEventHops}
                    onChange={(e) => setMaxEventHops(Number(e.target.value) || 5)}
                  />
                </label>
                <label className="sf-field">
                  <span>Default Max Steps</span>
                  <input
                    type="number"
                    min={1}
                    max={100}
                    className="sf-input"
                    value={defaultMaxSteps}
                    onChange={(e) => setDefaultMaxSteps(Number(e.target.value) || 12)}
                  />
                </label>
                <label className="sf-field">
                  <span>Approval Timeout (secs)</span>
                  <input
                    type="number"
                    min={30}
                    className="sf-input"
                    value={approvalTimeoutSecs}
                    onChange={(e) => setApprovalTimeoutSecs(Number(e.target.value) || 900)}
                  />
                </label>
              </div>
            </div>

            <div className="sf-settings-actions">
              <button type="submit" className="settings-btn-primary" disabled={saving}>
                {saving
                  ? "Saving…"
                  : budgetsEnabled
                    ? "Save Guardrails & Budgets"
                    : "Save Guardrails"}
              </button>
            </div>
          </div>
        )}
      </div>
    </form>
  );
};
