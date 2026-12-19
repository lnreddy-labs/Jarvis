import React, { useEffect, useState } from "react";
import { jarvisClient } from "../lib/client";
import type { AgentSummary, MessageRecord, RunRecord } from "../types/jarvis";
import { MarkdownBody } from "./MarkdownBody";
import { ToolStepCard } from "./ToolStepCard";

interface AgentStudioProps {
  agents: AgentSummary[];
  initialAgentId?: string | null;
  onSaved: (agentId: string) => Promise<void>;
  onOpenThread: (threadId: string) => void;
}

const DEFAULT_TEMPLATE = `---
id: release-watcher
name: Release Readiness Watcher
version: 1.0.0
description: Checks recent repository status and summarizes release readiness.
enabled: true
max_steps: 6
triggers:
  - type: manual
mcp_servers: []
tools:
  - github_list_recent_prs
  - memory_search
  - memory_write
  - teams_post_message
permissions:
  network: restricted
  filesystem: read-only
  execution: sandbox-only
  auto_approve_tools:
    - github_list_recent_prs
    - memory_search
    - memory_write
  require_approval_tools:
    - teams_post_message
---

# Release Readiness Watcher Runbook

1. Inspect recent PRs or commits via \`github_list_recent_prs\`.
2. Search cross-agent memory with \`memory_search\` for known blockers.
3. Produce a concise Go/No-Go checklist and save the result via \`memory_write\`.
`;

export const AgentStudio: React.FC<AgentStudioProps> = ({
  agents,
  initialAgentId,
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
  const [splitPreviewOpen, setSplitPreviewOpen] = useState(true);
  const [previewRun, setPreviewRun] = useState<RunRecord | null>(null);
  const [previewMessages, setPreviewMessages] = useState<MessageRecord[]>([]);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  useEffect(() => {
    if (initialAgentId) {
      setSelectedId(initialAgentId);
    }
  }, [initialAgentId]);

  useEffect(() => {
    if (selectedId === "__new__") return;
    let active = true;
    setFeedback(null);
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
      setFeedback({
        kind: "ok",
        text: `Generated AGENT.md for "${res.id}". Review on the left and click Save & Dry Run to test side-by-side.`,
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
      const res = await jarvisClient.saveAgent(cleanId, rawContent);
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
    setTesting(true);
    setSplitPreviewOpen(true);
    setFeedback(null);
    try {
      const saved = await jarvisClient.saveAgent(cleanId, rawContent);
      setSelectedId(saved.id);
      setAgentId(saved.id);
      await onSaved(saved.id);
      const run = await jarvisClient.triggerAgent(saved.id, undefined, undefined, true);
      setPreviewRun(run);
      const msgs = await jarvisClient.listMessages(run.thread_id);
      setPreviewMessages(msgs.slice(-8));
      await onSaved(saved.id);
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setTesting(false);
    }
  };

  const handleDelete = async () => {
    if (selectedId === "__new__") return;
    setFeedback(null);
    try {
      await jarvisClient.deleteAgent(selectedId);
      setSelectedId("__new__");
      setAgentId("new-agent");
      setRawContent(DEFAULT_TEMPLATE);
      setPreviewRun(null);
      setPreviewMessages([]);
      await onSaved("");
      setFeedback({ kind: "ok", text: `Deleted agent "${selectedId}".` });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  return (
    <div className="workspace-view">
      <div className="view-header view-header-row">
        <div>
          <h2>AGENT.md Studio & Live Dry-Run Split</h2>
          <p className="muted">
            Generate agents from plain English, edit YAML permissions, hot-reload to disk, and test side-by-side.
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
          placeholder="Describe a workflow (e.g., Monitor GitHub PRs for missing tests and emit github.pr.flagged events)..."
          value={nlPrompt}
          onChange={(e) => setNlPrompt(e.target.value)}
          disabled={generating}
        />
        <button type="submit" className="btn-primary" disabled={generating || !nlPrompt.trim()}>
          {generating ? "Generating..." : "Generate with Gemini"}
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
            onChange={(e) => setAgentId(e.target.value)}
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
          {selectedId !== "__new__" && (
            <button type="button" className="btn-danger-ghost" onClick={handleDelete}>
              Delete
            </button>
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
          onChange={(e) => setRawContent(e.target.value)}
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
                      {previewRun.status}
                    </span>
                    <span>·</span>
                    <span>{previewRun.steps_taken} steps</span>
                    {typeof previewRun.duration_ms === "number" && (
                      <>
                        <span>·</span>
                        <span>{(previewRun.duration_ms / 1000).toFixed(1)}s</span>
                      </>
                    )}
                  </div>
                ) : (
                  <span className="muted">Simulated — mutating tools never fire externally</span>
                )}
              </div>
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

            <div className="studio-preview-body">
              {testing && (
                <div className="empty-hint">Running agent in safe dry-run mode...</div>
              )}
              {!testing && previewMessages.length === 0 && (
                <div className="empty-state-box">
                  Click <strong>Save &amp; Dry Run</strong> to test this <code>AGENT.md</code> live right here without leaving the editor.
                </div>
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
