import React, { useEffect, useState } from "react";
import { emitToast } from "../../lib/toast";
import { activityActions, useActivityStore } from "../../state/activityStore";
import { settingsActions, useSettingsStore } from "../../state/settingsStore";
import { useWorkforceStore } from "../../state/workforceStore";
import type { AutonomyTier, RiskLevel } from "../../types/jarvis";

export const AutonomyRulesSettings: React.FC = () => {
  const { settings, saving } = useSettingsStore();
  const rules = useActivityStore((s) => s.rules);
  const agents = useWorkforceStore((s) => s.agents);

  const [defaultTier, setDefaultTier] = useState<AutonomyTier>("recommend");
  const [creatingRule, setCreatingRule] = useState(false);
  const [ruleAgentId, setRuleAgentId] = useState<string>("");
  const [ruleToolPattern, setRuleToolPattern] = useState("");
  const [ruleResourcePattern, setRuleResourcePattern] = useState("");
  const [ruleMaxRisk, setRuleMaxRisk] = useState<RiskLevel>("medium");
  const [ruleTtlHours, setRuleTtlHours] = useState("24");
  const [ruleNote, setRuleNote] = useState("");
  const [busyId, setBusyId] = useState<string | null>(null);

  useEffect(() => {
    void activityActions.refreshRules();
    if (!settings) {
      void settingsActions.loadSettings();
    } else if (settings.autonomy?.default_tier) {
      setDefaultTier(settings.autonomy.default_tier);
    }
  }, [settings]);

  const handleSaveDefaultTier = async (next: AutonomyTier) => {
    setDefaultTier(next);
    try {
      await settingsActions.patchSettings({ autonomy: { default_tier: next } });
      emitToast({
        kind: "ok",
        title: "Default autonomy tier updated",
        detail: `Set global default to ${next}`,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Failed to save default autonomy tier",
        detail: err instanceof Error ? err.message : undefined,
      });
    }
  };

  const handleAddRule = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!ruleToolPattern.trim() || creatingRule) return;
    setCreatingRule(true);
    try {
      await activityActions.createRule({
        agent_id: ruleAgentId || null,
        tool_pattern: ruleToolPattern.trim(),
        resource_pattern: ruleResourcePattern.trim() || null,
        max_risk: ruleMaxRisk,
        ttl_hours: ruleTtlHours.trim() ? Number(ruleTtlHours) : null,
        note: ruleNote.trim() || null,
      });
      setRuleToolPattern("");
      setRuleResourcePattern("");
      setRuleNote("");
      emitToast({ kind: "ok", title: "Standing rule created" });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not create standing rule",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setCreatingRule(false);
    }
  };

  const handleToggleRule = async (id: string, enabled: boolean) => {
    setBusyId(id);
    try {
      await activityActions.updateRule(id, { enabled });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not update standing rule",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setBusyId(null);
    }
  };

  const handleRevoke = async (id: string) => {
    setBusyId(id);
    try {
      await activityActions.revokeRule(id);
      emitToast({ kind: "info", title: "Standing rule revoked" });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not revoke standing rule",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className="sf-settings-section">
      <div className="settings-group">
        <div className="settings-group-label">Global Autonomy Tier Default</div>
        <p className="sf-settings-desc">
          New specialists inherit their archetype default (<code>researcher</code>/
          <code>sentinel</code> → <strong>Observe</strong>; <code>engineer</code>/
          <code>analyst</code>/<code>custom</code> → <strong>Recommend</strong>). Missions without
          an explicit tier use the global default below.
        </p>
        <div className="sf-pill-row">
          {(
            [
              ["observe", "Observe · Read-only"],
              ["recommend", "Recommend · Approve mutations"],
              ["execute", "Execute · Scoped autonomy"],
            ] as Array<[AutonomyTier, string]>
          ).map(([tier, label]) => (
            <button
              key={tier}
              type="button"
              disabled={saving}
              className={`sf-chip-btn ${defaultTier === tier ? "active" : ""}`}
              onClick={() => void handleSaveDefaultTier(tier)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      <div className="settings-group">
        <div className="settings-group-label">Add Standing Trust Rule</div>
        <form className="sf-settings-card" onSubmit={(e) => void handleAddRule(e)}>
          <div className="sf-field-grid">
            <label className="sf-field">
              <span>Specialist Scope</span>
              <select
                className="sf-select"
                value={ruleAgentId}
                onChange={(e) => setRuleAgentId(e.target.value)}
              >
                <option value="">Any specialist</option>
                {agents.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.name} (@{a.id})
                  </option>
                ))}
              </select>
            </label>
            <label className="sf-field">
              <span>Tool Pattern</span>
              <input
                type="text"
                className="sf-input"
                required
                placeholder="e.g. mcp:github:* or edit"
                value={ruleToolPattern}
                onChange={(e) => setRuleToolPattern(e.target.value)}
              />
            </label>
            <label className="sf-field">
              <span>Resource Pattern (optional)</span>
              <input
                type="text"
                className="sf-input"
                placeholder="e.g. wiki/syntheses/*"
                value={ruleResourcePattern}
                onChange={(e) => setRuleResourcePattern(e.target.value)}
              />
            </label>
            <label className="sf-field">
              <span>Max Risk</span>
              <select
                className="sf-select"
                value={ruleMaxRisk}
                onChange={(e) => setRuleMaxRisk(e.target.value as RiskLevel)}
              >
                <option value="low">Low</option>
                <option value="medium">Medium</option>
                <option value="high">High</option>
              </select>
            </label>
            <label className="sf-field">
              <span>TTL Hours (blank = no expiry)</span>
              <input
                type="number"
                min={1}
                className="sf-input"
                value={ruleTtlHours}
                onChange={(e) => setRuleTtlHours(e.target.value)}
              />
            </label>
            <label className="sf-field">
              <span>Note (optional)</span>
              <input
                type="text"
                className="sf-input"
                placeholder="Why this grant is trusted"
                value={ruleNote}
                onChange={(e) => setRuleNote(e.target.value)}
              />
            </label>
          </div>
          <div className="sf-settings-card-foot">
            <button
              type="submit"
              className="settings-btn-primary"
              disabled={creatingRule || !ruleToolPattern.trim()}
            >
              {creatingRule ? "Adding…" : "+ Add Standing Rule"}
            </button>
          </div>
        </form>
      </div>

      <div className="settings-group">
        <div className="settings-group-label">Active Standing Rules ({rules.length})</div>
        {rules.length === 0 ? (
          <div className="empty-hint">
            No standing trust rules configured. Add one above or grant a 24-hour rule from any
            Approval Card.
          </div>
        ) : (
          <div className="stack">
            {rules.map((r) => {
              const isEnabled = r.enabled !== false;
              return (
                <div key={r.id} className={`rule-row ${isEnabled ? "" : "is-disabled"}`}>
                  <div className="sf-rule-main">
                    <div className="sf-title-row">
                      <span className="tool-tag">{r.tool_pattern || r.tool_name || "*"}</span>
                      {r.max_risk && <span className="sf-mini-tag">≤ {r.max_risk}</span>}
                      {typeof r.match_count === "number" && r.match_count > 0 && (
                        <span className="sf-mini-tag">{r.match_count} matches</span>
                      )}
                      {!isEnabled && <span className="sf-mini-tag">Disabled</span>}
                    </div>
                    <div className="sf-rule-meta">
                      {r.agent_id || "All specialists"}
                      {r.resource_pattern ? ` · resource: ${r.resource_pattern}` : ""}
                      {r.expires_at
                        ? ` · expires ${new Date(r.expires_at).toLocaleString()}`
                        : " · no expiry"}
                      {r.note ? ` · ${r.note}` : ""}
                    </div>
                  </div>
                  <div className="sf-btn-group">
                    <button
                      type="button"
                      className="btn-ghost btn-xs"
                      disabled={busyId === r.id}
                      onClick={() => void handleToggleRule(r.id, !isEnabled)}
                    >
                      {isEnabled ? "Disable" : "Enable"}
                    </button>
                    <button
                      type="button"
                      className="btn-danger-ghost btn-xs"
                      disabled={busyId === r.id}
                      onClick={() => void handleRevoke(r.id)}
                    >
                      Revoke
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
};
