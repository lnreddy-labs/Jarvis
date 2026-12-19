import React, { useEffect, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type {
  AgentSummary,
  MessageRecord,
  ProvidersStatusResponse,
  RunRecord,
} from "../types/jarvis";
import { MarkdownBody } from "./MarkdownBody";
import { ToolStepCard } from "./ToolStepCard";

interface AgentStudioProps {
  agents: AgentSummary[];
  initialAgentId?: string | null;
  providersStatus?: ProvidersStatusResponse | null;
  onSaved: (agentId: string) => Promise<void>;
  onOpenThread: (threadId: string) => void;
}

const DEFAULT_TEMPLATE = `---
id: release-watcher
name: Release Readiness Watcher
version: 1.0.0
description: Checks repository status, reviews open PRs, and records a release readiness brief in the Knowledge Base.
enabled: true
permission_mode: assisted
agent_mode: autopilot
fresh_thread_per_run: true
max_steps: 8
triggers:
  - type: manual
mcp_servers: []
tools: []
permissions:
  network: restricted
  filesystem: read-only
  execution: sandbox-only
  auto_approve_tools: []
  require_approval_tools: []
---

# Release Readiness Watcher Runbook

1. Inspect recent git status, commits, and test health in the active workspace.
2. Check the Personal Knowledge Base (\`index.md\` and \`wiki/\`) for known release blockers or checklists.
3. Produce a concise Go/No-Go readiness report and update the relevant project page in \`wiki/projects/\` if new blockers are found.
`;

const TERMINAL_RUN_STATUSES = new Set<RunRecord["status"]>([
  "completed",
  "failed",
  "canceled",
  "waiting_approval",
  "waiting_input",
  "waiting_auth",
]);

function syncFrontmatterId(raw: string, nextId: string): string {
  const clean = nextId.trim().toLowerCase();
  if (!clean) return raw;
  return raw.replace(/^(---\r?\n[\s\S]*?^id:\s*)([^\r\n]+)(\r?\n[\s\S]*?^---)/m, `$1${clean}$3`);
}

function extractFrontmatterId(raw: string): string | null {
  const match = /^---\r?\n[\s\S]*?^id:\s*["']?([a-zA-Z0-9_-]+)["']?\s*$/m.exec(raw);
  return match ? match[1].trim().toLowerCase() : null;
}

export const AgentStudio: React.FC<AgentStudioProps> = ({
  agents,
  initialAgentId,
  providersStatus,
  onSaved,
  onOpenThread,
}) => {
  const [selectedId, setSelectedId] = useState<string>(initialAgentId || "__new__");
  const [agentId, setAgentId] = useState<string>("release-watcher");
  const [rawContent, setRawContent] = useState<string>(DEFAULT_TEMPLATE);
  const [nlPrompt, setNlPrompt] = useState<string>("");
  const [generating, setGenerating] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [splitPreviewOpen, setSplitPreviewOpen] = useState(true);
  const [previewRun, setPreviewRun] = useState<RunRecord | null>(null);
  const [previewMessages, setPreviewMessages] = useState<MessageRecord[]>([]);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const pollTimerRef = useRef<number | null>(null);

  const stopPolling = () => {
    if (pollTimerRef.current !== null) {
      window.clearInterval(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  };

  useEffect(() => {
    return () => stopPolling();
  }, []);

  useEffect(() => {
    if (initialAgentId) {
      setSelectedId(initialAgentId);
      setConfirmDelete(false);
    }
  }, [initialAgentId]);

  useEffect(() => {
    if (selectedId === "__new__") return;
    let active = true;
    setFeedback(null);
    setConfirmDelete(false);
    jarvisClient
      .getAgentRaw(selectedId)
      .then((res) => {
        if (!active) return;
        setAgentId(res.id);
        setRawContent(res.raw);
      })
      .catch((err) => {
        if (!active) return;
        setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
      });
    return () => {
      active = false;
    };
  }, [selectedId]);

  const handleAgentIdInputChange = (val: string) => {
    setAgentId(val);
    setRawContent((prev) => syncFrontmatterId(prev, val));
  };

  const handleRawEditorChange = (val: string) => {
    setRawContent(val);
    const parsedId = extractFrontmatterId(val);
    if (parsedId && selectedId === "__new__") {
      setAgentId(parsedId);
    }
  };

  const handleGenerate = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!nlPrompt.trim() || generating) return;
    setGenerating(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.generateAgent(nlPrompt.trim());
      setSelectedId("__new__");
      setAgentId(res.id);
      setRawContent(res.raw);
      setConfirmDelete(false);
      setFeedback({
        kind: "ok",
        text: `Jarvis generated AGENT.md for "${res.id}". Review on the left and click Save & Dry Run to test side-by-side.`,
      });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setGenerating(false);
    }
  };

  const handleSave = async () => {
    const cleanId = agentId.trim().toLowerCase();
    if (!cleanId || !rawContent.trim() || saving) return;
    setSaving(true);
    setFeedback(null);
    try {
      const syncedRaw = syncFrontmatterId(rawContent, cleanId);
      setRawContent(syncedRaw);
      const res = await jarvisClient.saveAgent(cleanId, syncedRaw);
      setSelectedId(res.id);
      setAgentId(res.id);
      await onSaved(res.id);
      setFeedback({
        kind: "ok",
        text: `Saved ./agents/${res.id}/AGENT.md and hot-reloaded the runtime.`,
      });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setSaving(false);
    }
  };

  const handleSplitDryRun = async () => {
    const cleanId = agentId.trim().toLowerCase();
    if (!cleanId || testing) return;
    stopPolling();
    setTesting(true);
    setSplitPreviewOpen(true);
    setFeedback(null);
    try {
      const syncedRaw = syncFrontmatterId(rawContent, cleanId);
      setRawContent(syncedRaw);
      const saved = await jarvisClient.saveAgent(cleanId, syncedRaw);
      setSelectedId(saved.id);
      setAgentId(saved.id);
      await onSaved(saved.id);

      const run = await jarvisClient.triggerAgent(saved.id, undefined, undefined, true, undefined, true);
      setPreviewRun(run);
      const initialMsgs = await jarvisClient.listMessages(run.thread_id);
      setPreviewMessages(initialMsgs.slice(-12));

      let attempts = 0;
      const pollOnce = async () => {
        attempts += 1;
        try {
          const [runsList, msgs] = await Promise.all([
            jarvisClient.listRuns(),
            jarvisClient.listMessages(run.thread_id),
          ]);
          const latest = runsList.find((r) => r.id === run.id);
          if (latest) setPreviewRun(latest);
          setPreviewMessages(msgs.slice(-16));

          if ((latest && TERMINAL_RUN_STATUSES.has(latest.status)) || attempts >= 90) {
            stopPolling();
            setTesting(false);
            await onSaved(saved.id);
          }
        } catch {
          if (attempts >= 90) {
            stopPolling();
            setTesting(false);
          }
        }
      };

      pollTimerRef.current = window.setInterval(() => {
        void pollOnce();
      }, 1200);
    } catch (err) {
      stopPolling();
      setTesting(false);
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleCancelDryRun = async () => {
    if (!previewRun) return;
    try {
      await jarvisClient.cancelRun(previewRun.id, "Stopped from Agent Studio");
      stopPolling();
      setTesting(false);
      const [runsList, msgs] = await Promise.all([
        jarvisClient.listRuns(),
        jarvisClient.listMessages(previewRun.thread_id),
      ]);
      const latest = runsList.find((r) => r.id === previewRun.id);
      if (latest) setPreviewRun(latest);
      setPreviewMessages(msgs.slice(-16));
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleDelete = async () => {
    if (selectedId === "__new__" || selectedId === "jarvis") return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      return;
    }
    setFeedback(null);
    try {
      await jarvisClient.deleteAgent(selectedId);
      const deletedName = selectedId;
      setSelectedId("__new__");
      setAgentId("release-watcher");
      setRawContent(DEFAULT_TEMPLATE);
      setPreviewRun(null);
      setPreviewMessages([]);
      setConfirmDelete(false);
      await onSaved("");
      setFeedback({ kind: "ok", text: `Deleted agent "${deletedName}".` });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const activeModelHint = providersStatus?.active_model
    ? `Active model: ${providersStatus.active_model}`
    : null;

  return (
    <div className="workspace-view">
      <div className="view-header view-header-row">
        <div>
          <h2>AGENT.md Studio &amp; Live Dry-Run</h2>
          <p className="muted">
            Generate specialist agents with Jarvis from plain English, edit YAML frontmatter &amp; permissions, hot-reload to disk, and stream dry runs side-by-side.
            {activeModelHint ? ` (${activeModelHint})` : ""}
          </p>
        </div>
        <button
          type="button"
          className="btn-ghost"
          onClick={() => setSplitPreviewOpen((prev) => !prev)}
        >
          {splitPreviewOpen ? "Hide Dry-Run Pane" : "Show Dry-Run Pane"}
        </button>
      </div>

      <form className="studio-generator" onSubmit={handleGenerate}>
        <input
          type="text"
          placeholder="Describe an agent for Jarvis to draft (e.g., Audit PRs for missing tests and summarize risks into the Knowledge Base)..."
          value={nlPrompt}
          onChange={(e) => setNlPrompt(e.target.value)}
          disabled={generating}
        />
        <button
          type="submit"
          className="btn-primary"
          disabled={generating || !nlPrompt.trim()}
          title={activeModelHint ? `Draft AGENT.md using Jarvis (${activeModelHint})` : "Draft AGENT.md with Jarvis"}
        >
          {generating ? "Drafting..." : "Generate with Jarvis"}
        </button>
      </form>

      <div className="studio-toolbar">
        <div className="studio-selector-group">
          <label className="field-label" htmlFor="studio-agent-select">
            Loaded Agent
          </label>
          <select
            id="studio-agent-select"
            value={selectedId}
            onChange={(e) => {
              const val = e.target.value;
              setSelectedId(val);
              setConfirmDelete(false);
              if (val === "__new__") {
                setAgentId("release-watcher");
                setRawContent(DEFAULT_TEMPLATE);
              }
            }}
          >
            <option value="__new__">+ New AGENT.md</option>
            {agents.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name} ({a.id})
              </option>
            ))}
          </select>
        </div>

        <div className="studio-selector-group">
          <label className="field-label" htmlFor="studio-agent-id">
            Agent ID
          </label>
          <input
            id="studio-agent-id"
            type="text"
            value={agentId}
            disabled={selectedId === "jarvis"}
            onChange={(e) => handleAgentIdInputChange(e.target.value)}
            placeholder="kebab-case-id"
          />
        </div>

        <div className="studio-actions">
          <button type="button" className="btn-secondary" disabled={saving} onClick={handleSave}>
            {saving ? "Saving..." : "Save & Hot Reload"}
          </button>
          <button
            type="button"
            className="btn-primary"
            disabled={testing}
            onClick={handleSplitDryRun}
          >
            {testing ? "Running Dry Run..." : "Save & Dry Run"}
          </button>
          {selectedId !== "__new__" && selectedId !== "jarvis" && (
            confirmDelete ? (
              <>
                <button type="button" className="btn-danger-ghost" onClick={handleDelete}>
                  Confirm Delete
                </button>
                <button type="button" className="btn-ghost" onClick={() => setConfirmDelete(false)}>
                  Cancel
                </button>
              </>
            ) : (
              <button type="button" className="btn-danger-ghost" onClick={handleDelete}>
                Delete
              </button>
            )
          )}
          {selectedId === "jarvis" && (
            <span className="muted" style={{ fontSize: 11.5 }}>Primary assistant (protected)</span>
          )}
        </div>
      </div>

      {feedback && (
        <div className={`feedback-banner ${feedback.kind === "ok" ? "feedback-ok" : "feedback-err"}`}>
          {feedback.text}
        </div>
      )}

      <div className={`studio-split ${splitPreviewOpen ? "with-preview" : ""}`}>
        <textarea
          className="studio-editor"
          value={rawContent}
          onChange={(e) => handleRawEditorChange(e.target.value)}
          spellCheck={false}
        />

        {splitPreviewOpen && (
          <div className="studio-preview-pane">
            <div className="studio-preview-head">
              <div>
                <div className="section-label" style={{ marginBottom: 2 }}>
                  LIVE DRY-RUN OUTPUT
                </div>
                {previewRun ? (
                  <div className="meta-line">
                    <span className={`status-text status-text-${previewRun.status}`}>
                      {previewRun.status.replace("_", " ")}
                    </span>
                    <span>·</span>
                    <span>{previewRun.steps_taken} steps</span>
                    {typeof previewRun.duration_ms === "number" && (
                      <>
                        <span>·</span>
                        <span>{(previewRun.duration_ms / 1000).toFixed(1)}s</span>
                      </>
                    )}
                    {previewRun.dry_run && (
                      <>
                        <span>·</span>
                        <span>dry run</span>
                      </>
                    )}
                  </div>
                ) : (
                  <span className="muted">Simulated — mutating actions never fire externally</span>
                )}
              </div>
              <div className="btn-row">
                {testing && previewRun && (
                  <button
                    type="button"
                    className="btn-danger-ghost btn-xs"
                    onClick={() => void handleCancelDryRun()}
                  >
                    Stop
                  </button>
                )}
                {previewRun && (
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => onOpenThread(previewRun.thread_id)}
                  >
                    Open Full Thread ↗
                  </button>
                )}
              </div>
            </div>

            <div className="studio-preview-body">
              {testing && (
                <div className="empty-hint">
                  Live polling dry-run output for <strong>{agentId}</strong>…
                </div>
              )}
              {!testing && previewMessages.length === 0 && (
                <div className="empty-state-box">
                  Click <strong>Save &amp; Dry Run</strong> to test this <code>AGENT.md</code> live right here without leaving the editor.
                </div>
              )}
              {previewRun?.error && (
                <div className="feedback-banner feedback-err">{previewRun.error}</div>
              )}
              {previewMessages.map((m) =>
                m.role === "tool" ? (
                  <ToolStepCard key={m.id} message={m} />
                ) : (
                  <div key={m.id} className={`msg msg-${m.role}`}>
                    <div className="msg-meta">
                      <strong>{m.role === "user" ? "Trigger" : agentId}</strong>
                      <span>{new Date(m.created_at).toLocaleTimeString()}</span>
                    </div>
                    {m.role === "assistant" ? (
                      <MarkdownBody content={m.content} />
                    ) : (
                      <div className="msg-user-text">{m.content}</div>
                    )}
                  </div>
                )
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
