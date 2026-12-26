import React, { useEffect, useState } from "react";
import { jarvisClient } from "../../lib/client";
import type {
  AddSwarmWorkerRequest,
  CreateSwarmRequest,
  SwarmDetailResponse,
  SwarmRecord,
  SwarmWorkerRecord,
  SwarmWorkspaceMode,
} from "../../types/jarvis";
import {
  createEmptyDraft,
  sanitizeRosterName,
  type AgentOption,
  type SwarmPreset,
  type WorkerDraft,
} from "./types";

export interface AddWorkerModalProps {
  activeSwarm: SwarmRecord;
  agentOptions: AgentOption[];
  availableModels: string[];
  onClose: () => void;
  onError: (message: string | null) => void;
  onWorkerAdded: (created: SwarmWorkerRecord) => Promise<void>;
}

export const AddWorkerModal: React.FC<AddWorkerModalProps> = ({
  activeSwarm,
  agentOptions,
  availableModels,
  onClose,
  onError,
  onWorkerAdded,
}) => {
  const [newWorkerName, setNewWorkerName] = useState("");
  const [newWorkerAgentId, setNewWorkerAgentId] = useState("jarvis");
  const [newWorkerRole, setNewWorkerRole] = useState("");
  const [newWorkerModel, setNewWorkerModel] = useState("");
  const [newWorkerWorkspaceMode, setNewWorkerWorkspaceMode] =
    useState<SwarmWorkspaceMode>("inherit");
  const [newWorkerBrief, setNewWorkerBrief] = useState("");
  const [addingWorker, setAddingWorker] = useState(false);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !addingWorker) {
        onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [addingWorker, onClose]);

  const handleAddWorkerSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (addingWorker) return;
    const cleanName = sanitizeRosterName(newWorkerName);
    if (!cleanName) {
      onError("Worker roster name is required (letters, numbers, hyphens, underscores).");
      return;
    }
    setAddingWorker(true);
    onError(null);
    try {
      const created = await jarvisClient.addSwarmWorker(activeSwarm.id, {
        roster_name: cleanName,
        agent_id: newWorkerAgentId || "jarvis",
        role: newWorkerRole.trim() || undefined,
        model: newWorkerModel.trim() || undefined,
        workspace_mode: newWorkerWorkspaceMode,
        brief: newWorkerBrief.trim() || undefined,
      });
      setNewWorkerName("");
      setNewWorkerRole("");
      setNewWorkerModel("");
      setNewWorkerWorkspaceMode("inherit");
      setNewWorkerBrief("");
      onClose();
      await onWorkerAdded(created);
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to add worker");
    } finally {
      setAddingWorker(false);
    }
  };

  return (
    <div
      className="swarm-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Add Worker to Swarm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !addingWorker) onClose();
      }}
    >
      <form
        className="swarm-modal swarm-modal-compact"
        onSubmit={(e) => void handleAddWorkerSubmit(e)}
      >
        <div className="swarm-modal-head">
          <div>
            <h3 className="swarm-modal-title">Add Worker</h3>
            <p className="swarm-modal-sub">
              Recruit a specialist into <strong>{activeSwarm.title}</strong>.
            </p>
          </div>
          <button
            type="button"
            className="btn-ghost btn-xs"
            disabled={addingWorker}
            onClick={onClose}
          >
            ✕
          </button>
        </div>

        <div className="swarm-modal-body">
          <div className="swarm-field-grid-2">
            <div className="swarm-form-field">
              <label className="swarm-form-label" htmlFor="add-worker-name">
                <span>Roster Name *</span>
              </label>
              <input
                id="add-worker-name"
                type="text"
                className="swarm-input"
                value={newWorkerName}
                onChange={(e) => setNewWorkerName(e.target.value)}
                placeholder="e.g. verifier"
                required
                autoFocus
              />
            </div>
            <div className="swarm-form-field">
              <label className="swarm-form-label" htmlFor="add-worker-agent">
                <span>Agent</span>
              </label>
              <select
                id="add-worker-agent"
                className="swarm-select-input"
                value={newWorkerAgentId}
                onChange={(e) => setNewWorkerAgentId(e.target.value)}
              >
                {agentOptions.map((opt) => (
                  <option key={opt.id} value={opt.id}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div className="swarm-field-grid-2">
            <div className="swarm-form-field">
              <label className="swarm-form-label" htmlFor="add-worker-role">
                <span>Role</span>
              </label>
              <input
                id="add-worker-role"
                type="text"
                className="swarm-input"
                value={newWorkerRole}
                onChange={(e) => setNewWorkerRole(e.target.value)}
                placeholder="e.g. Security Triage"
              />
            </div>
            <div className="swarm-form-field">
              <label className="swarm-form-label" htmlFor="add-worker-ws">
                <span>Workspace</span>
              </label>
              <select
                id="add-worker-ws"
                className="swarm-select-input"
                value={newWorkerWorkspaceMode}
                onChange={(e) => setNewWorkerWorkspaceMode(e.target.value as SwarmWorkspaceMode)}
              >
                <option value="inherit">Shared workspace</option>
                <option value="worktree">Isolated worktree</option>
              </select>
            </div>
          </div>

          {availableModels.length > 0 && (
            <div className="swarm-form-field">
              <label className="swarm-form-label" htmlFor="add-worker-model">
                <span>Model Override</span>
              </label>
              <select
                id="add-worker-model"
                className="swarm-select-input"
                value={newWorkerModel}
                onChange={(e) => setNewWorkerModel(e.target.value)}
              >
                <option value="">Default model</option>
                {availableModels.map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
              </select>
            </div>
          )}

          <div className="swarm-form-field">
            <label className="swarm-form-label" htmlFor="add-worker-brief">
              <span>Initial Brief (optional)</span>
            </label>
            <textarea
              id="add-worker-brief"
              className="swarm-textarea"
              value={newWorkerBrief}
              onChange={(e) => setNewWorkerBrief(e.target.value)}
              placeholder="Optional task assignment — wakes worker immediately"
              rows={3}
            />
          </div>
        </div>

        <div className="swarm-modal-foot">
          <button type="button" className="btn-ghost" disabled={addingWorker} onClick={onClose}>
            Cancel
          </button>
          <button
            type="submit"
            className="btn-primary"
            disabled={addingWorker || !sanitizeRosterName(newWorkerName)}
          >
            {addingWorker ? "Recruiting…" : "Add Worker"}
          </button>
        </div>
      </form>
    </div>
  );
};

export interface LaunchSwarmModalProps {
  initialPreset?: SwarmPreset;
  defaultWorkingDirectory: string;
  agentOptions: AgentOption[];
  availableModels: string[];
  onClose: () => void;
  onError: (message: string | null) => void;
  onSwarmCreated: (created: SwarmDetailResponse) => void;
}

export const LaunchSwarmModal: React.FC<LaunchSwarmModalProps> = ({
  initialPreset,
  defaultWorkingDirectory,
  agentOptions,
  availableModels,
  onClose,
  onError,
  onSwarmCreated,
}) => {
  const [launchGoal, setLaunchGoal] = useState(initialPreset?.goal ?? "");
  const [launchTitle, setLaunchTitle] = useState(initialPreset?.title ?? "");
  const [launchWorkDir, setLaunchWorkDir] = useState(defaultWorkingDirectory);
  const [launchAutoPlan, setLaunchAutoPlan] = useState(true);
  const [launchWorkers, setLaunchWorkers] = useState<WorkerDraft[]>([]);
  const [launching, setLaunching] = useState(false);
  const [pickingDir, setPickingDir] = useState(false);

  // Keep default working directory synced if it arrives after open
  useEffect(() => {
    if (!launchWorkDir && defaultWorkingDirectory) {
      setLaunchWorkDir(defaultWorkingDirectory);
    }
  }, [defaultWorkingDirectory, launchWorkDir]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !launching) {
        onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [launching, onClose]);

  const handlePickLaunchDir = async () => {
    setPickingDir(true);
    try {
      const res = await jarvisClient.pickWorkspaceFolder(
        launchWorkDir || defaultWorkingDirectory || undefined,
        "Select Swarm Working Directory"
      );
      if (!res.canceled && res.path) {
        setLaunchWorkDir(res.path);
      }
    } catch {
      // Ignore picker unavailability in browser-only environments
    } finally {
      setPickingDir(false);
    }
  };

  const handleAddDraftWorker = () => {
    const next = [...launchWorkers, createEmptyDraft(launchWorkers.length)];
    setLaunchWorkers(next);
    if (launchWorkers.length === 0) {
      setLaunchAutoPlan(false);
    }
  };

  const handleUpdateDraftWorker = (key: string, patch: Partial<WorkerDraft>) => {
    setLaunchWorkers((prev) => prev.map((w) => (w.key === key ? { ...w, ...patch } : w)));
  };

  const handleRemoveDraftWorker = (key: string) => {
    const next = launchWorkers.filter((w) => w.key !== key);
    setLaunchWorkers(next);
    if (next.length === 0) {
      setLaunchAutoPlan(true);
    }
  };

  const handleLaunchSwarm = async (e: React.FormEvent) => {
    e.preventDefault();
    const goal = launchGoal.trim();
    if (!goal || launching) return;

    const preparedWorkers: AddSwarmWorkerRequest[] = [];
    for (const draft of launchWorkers) {
      const cleanName = sanitizeRosterName(draft.roster_name);
      if (!cleanName) continue;
      preparedWorkers.push({
        roster_name: cleanName,
        agent_id: draft.agent_id || "jarvis",
        role: draft.role.trim() || undefined,
        model: draft.model.trim() || undefined,
        workspace_mode: draft.workspace_mode,
        brief: draft.brief.trim() || undefined,
      });
    }

    const payload: CreateSwarmRequest = {
      title: launchTitle.trim() || undefined,
      goal,
      working_directory: launchWorkDir.trim() || undefined,
      workers: preparedWorkers.length > 0 ? preparedWorkers : undefined,
      auto_start_coordinator: launchAutoPlan,
    };

    setLaunching(true);
    onError(null);
    try {
      const created = await jarvisClient.createSwarm(payload);
      onSwarmCreated(created);
      onClose();
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to launch swarm");
    } finally {
      setLaunching(false);
    }
  };

  return (
    <div
      className="swarm-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Launch New Swarm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !launching) onClose();
      }}
    >
      <form className="swarm-modal" onSubmit={(e) => void handleLaunchSwarm(e)}>
        <div className="swarm-modal-head">
          <div>
            <h3 className="swarm-modal-title">Launch New Swarm</h3>
            <p className="swarm-modal-sub">
              Define a shared goal and let the coordinator auto-plan or pre-configure specialist
              workers.
            </p>
          </div>
          <button type="button" className="btn-ghost btn-xs" disabled={launching} onClick={onClose}>
            ✕
          </button>
        </div>

        <div className="swarm-modal-body">
          <div className="swarm-form-field">
            <label className="swarm-form-label" htmlFor="swarm-goal-input">
              <span>Goal *</span>
            </label>
            <textarea
              id="swarm-goal-input"
              className="swarm-textarea"
              value={launchGoal}
              onChange={(e) => setLaunchGoal(e.target.value)}
              placeholder="Audit authentication module, write unit tests, and update docs"
              rows={3}
              required
              autoFocus
            />
          </div>

          <div className="swarm-field-grid-2">
            <div className="swarm-form-field">
              <label className="swarm-form-label" htmlFor="swarm-title-input">
                <span>Title (optional)</span>
              </label>
              <input
                id="swarm-title-input"
                type="text"
                className="swarm-input"
                value={launchTitle}
                onChange={(e) => setLaunchTitle(e.target.value)}
                placeholder="Auto-derived from goal if blank"
              />
            </div>

            <div className="swarm-form-field">
              <label className="swarm-form-label" htmlFor="swarm-workdir-input">
                <span>Working Directory</span>
              </label>
              <div className="swarm-dir-row">
                <input
                  id="swarm-workdir-input"
                  type="text"
                  className="swarm-input"
                  value={launchWorkDir}
                  onChange={(e) => setLaunchWorkDir(e.target.value)}
                  placeholder="Workspace path"
                />
                <button
                  type="button"
                  className="btn-secondary-sm"
                  disabled={pickingDir}
                  onClick={() => void handlePickLaunchDir()}
                >
                  {pickingDir ? "…" : "Browse"}
                </button>
              </div>
            </div>
          </div>

          {/* Execution Mode */}
          <div className="swarm-mode-box">
            <label className="swarm-toggle-row">
              <input
                type="checkbox"
                checked={launchAutoPlan}
                onChange={(e) => setLaunchAutoPlan(e.target.checked)}
              />
              <div>
                <div className="swarm-toggle-title">Auto-plan with Coordinator</div>
                <div className="swarm-toggle-desc">
                  Coordinator immediately analyzes the goal, recruits needed workers, and posts
                  scoped briefs to the board.
                </div>
              </div>
            </label>

            <div className="swarm-worker-drafts-head">
              <span className="swarm-form-label" style={{ margin: 0 }}>
                Pre-configured Workers ({launchWorkers.length})
              </span>
              <button type="button" className="btn-secondary-sm" onClick={handleAddDraftWorker}>
                + Add Worker
              </button>
            </div>

            {launchWorkers.map((draft, idx) => (
              <div key={draft.key} className="swarm-worker-draft-row">
                <div className="swarm-worker-draft-top">
                  <span className="swarm-form-label">Worker #{idx + 1}</span>
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => handleRemoveDraftWorker(draft.key)}
                  >
                    Remove
                  </button>
                </div>

                <div className="swarm-worker-draft-grid">
                  <input
                    type="text"
                    className="swarm-input"
                    value={draft.roster_name}
                    onChange={(e) =>
                      handleUpdateDraftWorker(draft.key, { roster_name: e.target.value })
                    }
                    placeholder="roster_name (e.g. backend)"
                    required
                  />
                  <select
                    className="swarm-select-input"
                    value={draft.agent_id}
                    onChange={(e) =>
                      handleUpdateDraftWorker(draft.key, { agent_id: e.target.value })
                    }
                    aria-label="Agent"
                  >
                    {agentOptions.map((opt) => (
                      <option key={opt.id} value={opt.id}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                  <input
                    type="text"
                    className="swarm-input"
                    value={draft.role}
                    onChange={(e) => handleUpdateDraftWorker(draft.key, { role: e.target.value })}
                    placeholder="Role (e.g. Backend Engineer)"
                  />
                  <select
                    className="swarm-select-input"
                    value={draft.workspace_mode}
                    onChange={(e) =>
                      handleUpdateDraftWorker(draft.key, {
                        workspace_mode: e.target.value as SwarmWorkspaceMode,
                      })
                    }
                    aria-label="Workspace mode"
                  >
                    <option value="inherit">Shared workspace</option>
                    <option value="worktree">Isolated git worktree</option>
                  </select>
                </div>

                {availableModels.length > 0 && (
                  <select
                    className="swarm-select-input"
                    value={draft.model}
                    onChange={(e) => handleUpdateDraftWorker(draft.key, { model: e.target.value })}
                    aria-label="Model override"
                  >
                    <option value="">Default model</option>
                    {availableModels.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                )}

                <input
                  type="text"
                  className="swarm-input"
                  value={draft.brief}
                  onChange={(e) => handleUpdateDraftWorker(draft.key, { brief: e.target.value })}
                  placeholder="Optional initial brief for this worker…"
                />
              </div>
            ))}
          </div>
        </div>

        <div className="swarm-modal-foot">
          <button type="button" className="btn-ghost" disabled={launching} onClick={onClose}>
            Cancel
          </button>
          <button
            type="submit"
            className="btn-primary"
            disabled={launching || !launchGoal.trim()}
          >
            {launching ? "Launching Swarm…" : "Launch Swarm"}
          </button>
        </div>
      </form>
    </div>
  );
};
