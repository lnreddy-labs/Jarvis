import React, { useEffect, useMemo, useState } from "react";
import {
  formatBudgetPresetOption,
  resolveLiveBudgetPresets,
  type NamedBudgetPreset,
} from "../../lib/budgetPresets";
import { emitToast } from "../../lib/toast";
import { chatActions } from "../../state/chatStore";
import { missionsActions } from "../../state/missionsStore";
import { navigationActions } from "../../state/navigationStore";
import {
  selectBudgetsEnabled,
  settingsActions,
  useSettingsStore,
} from "../../state/settingsStore";
import { useWorkforceStore } from "../../state/workforceStore";
import type { MissionMode, ThreadRecord } from "../../types/jarvis";

interface PromoteToMissionModalProps {
  thread: ThreadRecord;
  suggestedGoal: string;
  onClose: () => void;
}

export const PromoteToMissionModal: React.FC<PromoteToMissionModalProps> = ({
  thread,
  suggestedGoal,
  onClose,
}) => {
  const agents = useWorkforceStore((s) => s.agents);
  const settings = useSettingsStore((s) => s.settings);
  const budgetsEnabled = useSettingsStore(selectBudgetsEnabled);
  const livePresets = useMemo(() => resolveLiveBudgetPresets(settings), [settings]);

  const [title, setTitle] = useState(
    thread.title && thread.title !== "New thread" ? thread.title : ""
  );
  const [goal, setGoal] = useState(suggestedGoal);
  const [mode, setMode] = useState<MissionMode>("single");
  const [owner, setOwner] = useState(thread.agent_id || "jarvis");
  const [preset, setPreset] = useState<NamedBudgetPreset>("standard");
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!settings) {
      void settingsActions.loadSettings();
    }
  }, [settings]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!goal.trim() || submitting) return;
    setSubmitting(true);
    try {
      const res = await chatActions.promoteThreadToMission(thread.id, {
        title: title.trim() || undefined,
        goal: goal.trim(),
        mode,
        owner_agent_id: owner,
        budget: livePresets[preset],
        auto_start: true,
      });
      missionsActions.setSelectedMissionId(res.mission.id);
      emitToast({
        kind: "ok",
        title: "Promoted thread to Mission",
        detail: res.mission.title,
      });
      onClose();
      navigationActions.openSurface("missions", { subTab: "active" });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not promote thread",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div
      className="sf-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Promote thread to Mission"
      onClick={(e) => e.target === e.currentTarget && onClose()}
    >
      <form className="sf-modal-card" onSubmit={(e) => void handleSubmit(e)}>
        <div className="sf-modal-head">
          <h3>Promote to Async Mission</h3>
          <button
            type="button"
            className="sf-modal-close"
            aria-label="Close"
            onClick={onClose}
          >
            ×
          </button>
        </div>

        <p className="sf-modal-subtitle">
          {budgetsEnabled
            ? "Turns this conversation into a bounded, tracked Mission with safety budgets, deliverables, and crash recovery."
            : "Turns this conversation into a tracked async Mission with deliverables and crash recovery."}
        </p>

        <label className="sf-field">
          <span>Mission Goal</span>
          <textarea
            className="sf-textarea"
            rows={3}
            required
            placeholder="Describe the objective, expected deliverables, and any constraints…"
            value={goal}
            onChange={(e) => setGoal(e.target.value)}
          />
        </label>

        <div className="sf-field-grid">
          <label className="sf-field">
            <span>Title</span>
            <input
              type="text"
              className="sf-input"
              placeholder="Optional mission title"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
            />
          </label>

          <label className="sf-field">
            <span>Mode</span>
            <select
              className="sf-select"
              value={mode}
              onChange={(e) => setMode(e.target.value as MissionMode)}
            >
              <option value="single">Single Specialist</option>
              <option value="swarm">Multi-Worker Swarm</option>
            </select>
          </label>

          <label className="sf-field">
            <span>Owner</span>
            <select
              className="sf-select"
              value={owner}
              onChange={(e) => setOwner(e.target.value)}
            >
              <option value="jarvis">Jarvis</option>
              {agents
                .filter((a) => a.id !== "jarvis" && !a.archived)
                .map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.name}
                  </option>
                ))}
            </select>
          </label>

          {budgetsEnabled && (
            <label className="sf-field">
              <span>Safety Budget</span>
              <select
                className="sf-select"
                value={preset}
                onChange={(e) => setPreset(e.target.value as NamedBudgetPreset)}
              >
                <option value="quick">
                  {formatBudgetPresetOption("quick", livePresets.quick)}
                </option>
                <option value="standard">
                  {formatBudgetPresetOption("standard", livePresets.standard)}
                </option>
                <option value="deep">
                  {formatBudgetPresetOption("deep", livePresets.deep)}
                </option>
              </select>
            </label>
          )}
        </div>

        <div className="sf-modal-foot">
          <button type="button" className="btn-ghost" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="btn-primary" disabled={submitting || !goal.trim()}>
            {submitting ? "Promoting…" : "Launch Mission"}
          </button>
        </div>
      </form>
    </div>
  );
};
