import React, { useState } from "react";
import { emitToast } from "../../lib/toast";
import { chatActions } from "../../state/chatStore";
import { missionsActions } from "../../state/missionsStore";
import { navigationActions } from "../../state/navigationStore";
import { useWorkforceStore } from "../../state/workforceStore";
import type { BudgetProfile, MissionBudget, MissionMode, ThreadRecord } from "../../types/jarvis";

interface PromoteToMissionModalProps {
  thread: ThreadRecord;
  suggestedGoal: string;
  onClose: () => void;
}

const PRESETS: Record<Exclude<BudgetProfile, "custom">, MissionBudget> = {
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
    max_tool_calls: 150,
    max_wall_clock_secs: 2400,
    max_workers: 4,
    warn_threshold_pct: 80,
  },
};

export const PromoteToMissionModal: React.FC<PromoteToMissionModalProps> = ({
  thread,
  suggestedGoal,
  onClose,
}) => {
  const agents = useWorkforceStore((s) => s.agents);
  const [title, setTitle] = useState(
    thread.title && thread.title !== "New thread" ? thread.title : ""
  );
  const [goal, setGoal] = useState(suggestedGoal);
  const [mode, setMode] = useState<MissionMode>("single");
  const [owner, setOwner] = useState(thread.agent_id || "jarvis");
  const [preset, setPreset] = useState<Exclude<BudgetProfile, "custom">>("standard");
  const [submitting, setSubmitting] = useState(false);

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
        budget: PRESETS[preset],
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
          <button type="button" className="btn-ghost btn-xs" onClick={onClose}>
            ×
          </button>
        </div>

        <p className="muted" style={{ fontSize: 12.5, margin: 0 }}>
          Turns this conversation into a bounded, tracked Mission with safety budgets,
          deliverables, and crash recovery.
        </p>

        <label className="sf-field">
          <span>Mission Goal</span>
          <textarea
            className="sf-textarea"
            rows={3}
            required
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

          <label className="sf-field">
            <span>Safety Budget</span>
            <select
              className="sf-select"
              value={preset}
              onChange={(e) =>
                setPreset(e.target.value as Exclude<BudgetProfile, "custom">)
              }
            >
              <option value="quick">Quick (150k tok · 20 tools · 5m)</option>
              <option value="standard">Standard (500k tok · 60 tools · 15m)</option>
              <option value="deep">Deep (1.5M tok · 150 tools · 40m)</option>
            </select>
          </label>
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
