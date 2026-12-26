import React from "react";
import type {
  AutomationRecord,
  EventRecipesResponse,
  HarnessStatusResponse,
  McpIntegration,
  ThreadAgentMode,
  ThreadPermissionMode,
  TriggerSpec,
} from "../../types/jarvis";
import { AutomationScheduleBuilder } from "./AutomationScheduleBuilder";
import { slugify } from "./scheduleHelpers";
import type { EditorDraft } from "./types";

export interface AutomationEditorModalProps {
  editorDraft: EditorDraft;
  automations: AutomationRecord[];
  integrations: McpIntegration[];
  harnessStatus: HarnessStatusResponse | null;
  availableModels: string[];
  eventRecipes: EventRecipesResponse | null;
  draftPreviewTriggers: TriggerSpec[];
  aiDraftPrompt: string;
  generatingAi: boolean;
  saving: boolean;
  editorError: string | null;
  pickingDir: boolean;
  pickingWatchDir: boolean;
  onAiDraftPromptChange: (value: string) => void;
  onAiGenerateDraft: (e: React.FormEvent) => Promise<void>;
  onUpdateDraft: (updater: (prev: EditorDraft) => EditorDraft) => void;
  onCopyText: (text: string, title: string, detail?: string) => Promise<void>;
  onBrowseAutomationDir: () => Promise<void>;
  onBrowseWatchDir: () => Promise<void>;
  onClose: () => void;
  onSave: (runAfterSave: boolean) => Promise<void>;
}

export const AutomationEditorModal: React.FC<AutomationEditorModalProps> = ({
  editorDraft,
  automations,
  integrations,
  harnessStatus,
  availableModels,
  eventRecipes,
  draftPreviewTriggers,
  aiDraftPrompt,
  generatingAi,
  saving,
  editorError,
  pickingDir,
  pickingWatchDir,
  onAiDraftPromptChange,
  onAiGenerateDraft,
  onUpdateDraft,
  onCopyText,
  onBrowseAutomationDir,
  onBrowseWatchDir,
  onClose,
  onSave,
}) => {
  return (
    <div
      className="auto-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={editorDraft.mode === "create" ? "Create Automation" : "Edit Automation"}
      onClick={() => !saving && onClose()}
    >
      <div className="auto-modal" onClick={(e) => e.stopPropagation()}>
        <div className="auto-modal-header">
          <div>
            <h3>
              {editorDraft.mode === "create"
                ? "New Automation"
                : `Edit Automation · ${editorDraft.name}`}
            </h3>
            <p className="muted" style={{ margin: "2px 0 0", fontSize: "12px" }}>
              Saved as a standard AGENT.md runbook and immediately reconciled in the live scheduler.
            </p>
          </div>
          <button
            type="button"
            className="btn-ghost"
            disabled={saving}
            onClick={onClose}
          >
            ✕
          </button>
        </div>

        <div className="auto-modal-body">
          {editorDraft.mode === "create" && (
            <form className="auto-ai-helper" onSubmit={onAiGenerateDraft}>
              <input
                type="text"
                placeholder="Optional: Describe what you want in plain English and let AI draft the automation..."
                value={aiDraftPrompt}
                onChange={(e) => onAiDraftPromptChange(e.target.value)}
                disabled={generatingAi}
              />
              <button
                type="submit"
                className="btn-secondary"
                disabled={generatingAi || !aiDraftPrompt.trim()}
              >
                {generatingAi ? "Drafting..." : "Draft with AI"}
              </button>
            </form>
          )}

          {editorError && <div className="studio-feedback err">{editorError}</div>}

          <div className="auto-form-grid">
            <div className="auto-field">
              <label className="field-label" htmlFor="auto-name">
                Name
              </label>
              <input
                id="auto-name"
                type="text"
                placeholder="e.g., Morning Commit & PR Digest"
                value={editorDraft.name}
                onChange={(e) => {
                  const name = e.target.value;
                  onUpdateDraft((prev) => ({
                    ...prev,
                    name,
                    id:
                      prev.mode === "create" && !prev.idTouched
                        ? slugify(name)
                        : prev.id,
                  }));
                }}
              />
            </div>

            <div className="auto-field">
              <label className="field-label" htmlFor="auto-id">
                Identifier (folder name)
              </label>
              <input
                id="auto-id"
                type="text"
                placeholder="morning-pr-digest"
                value={editorDraft.id}
                disabled={editorDraft.mode === "edit"}
                onChange={(e) => {
                  const value = e.target.value;
                  onUpdateDraft((prev) => ({ ...prev, id: slugify(value), idTouched: true }));
                }}
              />
            </div>
          </div>

          <div className="auto-field">
            <label className="field-label" htmlFor="auto-desc">
              Short Description
            </label>
            <input
              id="auto-desc"
              type="text"
              placeholder="One-line summary shown in the automations list"
              value={editorDraft.description}
              onChange={(e) => {
                const value = e.target.value;
                onUpdateDraft((prev) => ({ ...prev, description: value }));
              }}
            />
          </div>

          <AutomationScheduleBuilder
            editorDraft={editorDraft}
            automations={automations}
            eventRecipes={eventRecipes}
            draftPreviewTriggers={draftPreviewTriggers}
            pickingWatchDir={pickingWatchDir}
            onUpdateDraft={onUpdateDraft}
            onCopyText={onCopyText}
            onBrowseWatchDir={onBrowseWatchDir}
          />

          <div className="auto-field">
            <label className="field-label" htmlFor="auto-instructions">
              Instructions / Prompt
            </label>
            <textarea
              id="auto-instructions"
              rows={7}
              placeholder="Write clear step-by-step instructions for what this automation should inspect, summarize, or act on..."
              value={editorDraft.instructions}
              onChange={(e) => {
                const value = e.target.value;
                onUpdateDraft((prev) => ({ ...prev, instructions: value }));
              }}
            />
          </div>

          <div className="auto-form-grid">
            <div className="auto-field">
              <label className="field-label" htmlFor="auto-workdir">
                Working Directory (optional)
              </label>
              <div className="auto-workdir-row">
                <input
                  id="auto-workdir"
                  type="text"
                  placeholder={harnessStatus?.default_working_directory || "Daemon default"}
                  value={editorDraft.workingDirectory}
                  onChange={(e) => {
                    const value = e.target.value;
                    onUpdateDraft((prev) => ({ ...prev, workingDirectory: value }));
                  }}
                />
                <button
                  type="button"
                  className="btn-secondary auto-dir-browse-btn"
                  title="Browse for working directory folder…"
                  disabled={pickingDir}
                  onClick={() => void onBrowseAutomationDir()}
                >
                  {pickingDir ? "…" : "Browse…"}
                </button>
              </div>
            </div>

            <div className="auto-field">
              <label className="field-label" htmlFor="auto-model">
                Model Override (optional)
              </label>
              {availableModels.length > 0 ? (
                <select
                  id="auto-model"
                  value={editorDraft.model}
                  onChange={(e) => {
                    const value = e.target.value;
                    onUpdateDraft((prev) => ({ ...prev, model: value }));
                  }}
                >
                  <option value="">Use active default model</option>
                  {availableModels.map((m) => (
                    <option key={m} value={m}>
                      {m}
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  id="auto-model"
                  type="text"
                  placeholder="Leave blank for active default"
                  value={editorDraft.model}
                  onChange={(e) => {
                    const value = e.target.value;
                    onUpdateDraft((prev) => ({ ...prev, model: value }));
                  }}
                />
              )}
            </div>
          </div>

          <div className="auto-form-grid auto-form-grid-3">
            <div className="auto-field">
              <label className="field-label" htmlFor="auto-perm">
                Permission Mode
              </label>
              <select
                id="auto-perm"
                value={editorDraft.permissionMode}
                onChange={(e) => {
                  const value = e.target.value as ThreadPermissionMode;
                  onUpdateDraft((prev) => ({ ...prev, permissionMode: value }));
                }}
              >
                <option value="manual">Manual (Ask for approval)</option>
                <option value="assisted">Assisted (Safe reads auto)</option>
                <option value="allow-all">Allow All (Full auto)</option>
              </select>
            </div>

            <div className="auto-field">
              <label className="field-label" htmlFor="auto-mode">
                Agent Mode
              </label>
              <select
                id="auto-mode"
                value={editorDraft.agentMode}
                onChange={(e) => {
                  const value = e.target.value as ThreadAgentMode;
                  onUpdateDraft((prev) => ({ ...prev, agentMode: value }));
                }}
              >
                <option value="autopilot">Autopilot</option>
                <option value="interactive">Interactive</option>
                <option value="plan">Plan</option>
              </select>
            </div>

            <div className="auto-field">
              <label className="field-label" htmlFor="auto-steps">
                Max Steps
              </label>
              <input
                id="auto-steps"
                type="number"
                min={1}
                max={50}
                value={editorDraft.maxSteps}
                onChange={(e) => {
                  const value = Math.max(1, Math.min(50, Number(e.target.value) || 10));
                  onUpdateDraft((prev) => ({ ...prev, maxSteps: value }));
                }}
              />
            </div>
          </div>

          <div className="auto-options-row">
            <label className="auto-checkbox-inline">
              <input
                type="checkbox"
                checked={editorDraft.freshThreadPerRun}
                onChange={(e) => {
                  const checked = e.target.checked;
                  onUpdateDraft((prev) => ({ ...prev, freshThreadPerRun: checked }));
                }}
              />
              <span>Create a fresh thread for every run (recommended)</span>
            </label>
          </div>

          {integrations.length > 0 && (
            <div className="auto-field">
              <span className="field-label">Enabled MCP Servers</span>
              <div className="auto-mcp-grid">
                {integrations.map((mcp) => {
                  const checked = editorDraft.mcpServers.includes(mcp.id);
                  return (
                    <label key={mcp.id} className="auto-mcp-chip">
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={(e) => {
                          const isChecked = e.target.checked;
                          onUpdateDraft((prev) => {
                            const next = isChecked
                              ? Array.from(new Set([...prev.mcpServers, mcp.id]))
                              : prev.mcpServers.filter((x) => x !== mcp.id);
                            return { ...prev, mcpServers: next };
                          });
                        }}
                      />
                      <span>{mcp.name || mcp.id}</span>
                    </label>
                  );
                })}
              </div>
            </div>
          )}
        </div>

        <div className="auto-modal-footer">
          <button
            type="button"
            className="btn-ghost"
            disabled={saving}
            onClick={onClose}
          >
            Cancel
          </button>
          <div className="auto-modal-footer-right">
            <button
              type="button"
              className="btn-secondary"
              disabled={saving}
              onClick={() => onSave(false)}
            >
              {saving ? "Saving..." : "Save Automation"}
            </button>
            <button
              type="button"
              className="btn-primary"
              disabled={saving}
              onClick={() => onSave(true)}
            >
              {saving ? "Saving..." : "Save & Run Now"}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
