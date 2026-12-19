import React, { useEffect, useState } from "react";
import { jarvisClient } from "../lib/client";
import type {
  EvaluatorMetrics,
  McpIntegration,
  RunRecord,
  UpsertMcpServerRequest,
} from "../types/jarvis";

interface IntegrationsPanelProps {
  integrations: McpIntegration[];
  metrics: EvaluatorMetrics | null;
  runs: RunRecord[];
  replayingRunId: string | null;
  onRefresh: () => Promise<void>;
  onReplayRun: (runId: string) => Promise<void>;
}

interface McpFormState {
  originalId: string | null;
  name: string;
  transport: "stdio" | "http" | "sse";
  description: string;
  category: string;
  command: string;
  argsText: string;
  cwd: string;
  url: string;
  envText: string;
  headersText: string;
  enabled: boolean;
}

const EMPTY_FORM: McpFormState = {
  originalId: null,
  name: "",
  transport: "stdio",
  description: "",
  category: "",
  command: "npx",
  argsText: "",
  cwd: "",
  url: "",
  envText: "",
  headersText: "",
  enabled: true,
};

const MCP_PRESETS: Array<{ label: string; data: Partial<McpFormState> }> = [
  {
    label: "Filesystem",
    data: {
      name: "filesystem",
      transport: "stdio",
      command: "npx",
      argsText: "-y\n@modelcontextprotocol/server-filesystem\n.",
      category: "data",
      description: "Read and manage workspace files via official MCP Filesystem server",
    },
  },
  {
    label: "GitHub",
    data: {
      name: "github",
      transport: "stdio",
      command: "npx",
      argsText: "-y\n@modelcontextprotocol/server-github",
      envText: "GITHUB_PERSONAL_ACCESS_TOKEN=${env:GITHUB_TOKEN}",
      category: "dev",
      description: "GitHub repositories, issues, PRs, and code search",
    },
  },
  {
    label: "Fetch",
    data: {
      name: "fetch",
      transport: "stdio",
      command: "uvx",
      argsText: "mcp-server-fetch",
      category: "mcp",
      description: "Fetch and convert web pages to Markdown",
    },
  },
  {
    label: "Remote HTTP",
    data: {
      name: "remote-mcp",
      transport: "http",
      url: "https://mcp.example.com/mcp",
      headersText: "Authorization: Bearer ${env:MCP_API_TOKEN}",
      category: "remote",
      description: "Remote Streamable HTTP MCP endpoint",
    },
  },
];

function parseArgsText(raw: string): string[] {
  const trimmed = raw.trim();
  if (!trimmed) return [];
  if (trimmed.startsWith("[")) {
    try {
      const parsed = JSON.parse(trimmed);
      if (Array.isArray(parsed)) return parsed.map(String).filter(Boolean);
    } catch {
      // fall through
    }
  }
  if (trimmed.includes("\n")) {
    return trimmed
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter(Boolean);
  }
  return trimmed.split(/\s+/).filter(Boolean);
}

function parseKeyValueLines(raw: string, separator: "=" | ":"): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const idx = trimmed.indexOf(separator);
    if (idx <= 0) continue;
    const k = trimmed.slice(0, idx).trim();
    const v = trimmed.slice(idx + 1).trim();
    if (k) out[k] = v;
  }
  return out;
}

function formatKeyValueMap(map: Record<string, string> | undefined, separator: "=" | ": "): string {
  if (!map) return "";
  return Object.entries(map)
    .map(([k, v]) => `${k}${separator}${v}`)
    .join("\n");
}

function integrationToForm(item: McpIntegration): McpFormState {
  const transport =
    item.transport_type === "http" || item.transport_type === "sse"
      ? item.transport_type
      : "stdio";
  return {
    originalId: item.id,
    name: item.name,
    transport,
    description: item.description || "",
    category: item.category || "",
    command: item.command || "",
    argsText: (item.args ?? []).join("\n"),
    cwd: item.cwd || "",
    url: item.url || "",
    envText: formatKeyValueMap(item.env, "="),
    headersText: formatKeyValueMap(item.headers, ": "),
    enabled: item.enabled,
  };
}

export const IntegrationsPanel: React.FC<IntegrationsPanelProps> = ({
  integrations,
  metrics,
  runs,
  replayingRunId,
  onRefresh,
  onReplayRun,
}) => {
  const [checkingId, setCheckingId] = useState<string | null>(null);
  const [configPath, setConfigPath] = useState<string>("./data/mcp.json");
  const [rawJsonOpen, setRawJsonOpen] = useState(false);
  const [rawJsonText, setRawJsonText] = useState("");
  const [savingRaw, setSavingRaw] = useState(false);

  const [formOpen, setFormOpen] = useState(false);
  const [form, setForm] = useState<McpFormState>(EMPTY_FORM);
  const [savingForm, setSavingForm] = useState(false);

  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [expandedToolsIds, setExpandedToolsIds] = useState<Record<string, boolean>>({});
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  useEffect(() => {
    jarvisClient
      .getMcpConfig()
      .then((res) => {
        setConfigPath(res.path);
        setRawJsonText(res.raw);
      })
      .catch(() => {
        // ignore
      });
  }, [integrations.length]);

  const openAddForm = () => {
    setForm(EMPTY_FORM);
    setRawJsonOpen(false);
    setFormOpen(true);
    setFeedback(null);
  };

  const openEditForm = (item: McpIntegration) => {
    setForm(integrationToForm(item));
    setRawJsonOpen(false);
    setFormOpen(true);
    setFeedback(null);
  };

  const openRawJsonEditor = async () => {
    setFormOpen(false);
    setFeedback(null);
    try {
      const res = await jarvisClient.getMcpConfig();
      setConfigPath(res.path);
      setRawJsonText(res.raw);
      setRawJsonOpen(true);
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleSaveForm = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!form.name.trim() || savingForm) return;
    setSavingForm(true);
    setFeedback(null);
    try {
      const payload: UpsertMcpServerRequest = {
        name: form.name.trim(),
        type: form.transport,
        description: form.description.trim() || undefined,
        category: form.category.trim() || undefined,
        enabled: form.enabled,
        ...(form.transport === "stdio"
          ? {
              command: form.command.trim(),
              args: parseArgsText(form.argsText),
              cwd: form.cwd.trim() || undefined,
              env: parseKeyValueLines(form.envText, "="),
            }
          : {
              url: form.url.trim(),
              headers: parseKeyValueLines(form.headersText, ":"),
            }),
      };

      if (form.originalId) {
        await jarvisClient.updateMcpIntegration(form.originalId, payload);
        setFeedback({
          kind: "ok",
          text: `Updated MCP server "${payload.name}" in mcp.json.`,
        });
      } else {
        await jarvisClient.createMcpIntegration(payload);
        setFeedback({
          kind: "ok",
          text: `Added MCP server "${payload.name}" to mcp.json.`,
        });
      }
      setFormOpen(false);
      await onRefresh();
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setSavingForm(false);
    }
  };

  const handleSaveRawJson = async () => {
    if (savingRaw) return;
    setSavingRaw(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.saveMcpConfig(rawJsonText);
      setConfigPath(res.path);
      setRawJsonOpen(false);
      await onRefresh();
      setFeedback({
        kind: "ok",
        text: `Saved ${res.servers.length} MCP server(s) to ${res.path}.`,
      });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setSavingRaw(false);
    }
  };

  const handleToggle = async (item: McpIntegration) => {
    setFeedback(null);
    try {
      await jarvisClient.toggleMcpIntegration(item.id, !item.enabled);
      await onRefresh();
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleDelete = async (id: string) => {
    if (confirmDeleteId !== id) {
      setConfirmDeleteId(id);
      return;
    }
    setFeedback(null);
    try {
      await jarvisClient.deleteMcpIntegration(id);
      setConfirmDeleteId(null);
      await onRefresh();
      setFeedback({ kind: "ok", text: `Removed MCP server "${id}" from mcp.json.` });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleCheck = async (id: string) => {
    setCheckingId(id);
    setFeedback(null);
    try {
      const updated = await jarvisClient.checkMcpIntegration(id);
      await onRefresh();
      if (updated.tools && updated.tools.length > 0) {
        setExpandedToolsIds((prev) => ({ ...prev, [id]: true }));
      }
      setFeedback({
        kind: updated.status === "connected" ? "ok" : "err",
        text: `${updated.name}: ${updated.health_detail}`,
      });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setCheckingId(null);
    }
  };

  const handleReplay = async (runId: string) => {
    setFeedback(null);
    try {
      await onReplayRun(runId);
      setFeedback({ kind: "ok", text: "Started dry-run replay in a fresh thread." });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  return (
    <div className="workspace-view">
      <div className="view-header view-header-row">
        <div>
          <h2>MCP Servers &amp; Run Evaluators</h2>
          <p className="muted">
            Standard <code>mcp.json</code> (<code>mcpServers</code>) configuration compatible with Claude Desktop, Cursor, VS Code &amp; Copilot CLI. Stored at <code title={configPath}>{configPath}</code>.
          </p>
        </div>
        <div className="btn-row">
          <button type="button" className="btn-secondary" onClick={() => void openRawJsonEditor()}>
            Edit mcp.json
          </button>
          <button type="button" className="btn-primary" onClick={openAddForm}>
            + Add MCP Server
          </button>
        </div>
      </div>

      {feedback && (
        <div className={`feedback-banner ${feedback.kind === "ok" ? "feedback-ok" : "feedback-err"}`}>
          {feedback.text}
        </div>
      )}

      {/* Raw mcp.json Editor (supports copy/paste from Claude Desktop, Cursor, VS Code) */}
      {rawJsonOpen && (
        <div className="kb-drawer">
          <div className="kb-drawer-head">
            <div>
              <strong>Edit Standard <code>mcp.json</code></strong>
              <div className="muted" style={{ fontSize: 11.5 }}>
                Paste any standard <code>{`{ "mcpServers": { ... } }`}</code> or VS Code <code>{`{ "servers": { ... } }`}</code> config. Supports <code>{`\${env:VAR_NAME}`}</code> interpolation.
              </div>
            </div>
            <button type="button" className="btn-ghost btn-xs" onClick={() => setRawJsonOpen(false)}>
              Close
            </button>
          </div>
          <textarea
            className="studio-editor"
            style={{ minHeight: 240 }}
            value={rawJsonText}
            onChange={(e) => setRawJsonText(e.target.value)}
            spellCheck={false}
          />
          <div className="btn-row">
            <button
              type="button"
              className="btn-primary"
              disabled={savingRaw}
              onClick={() => void handleSaveRawJson()}
            >
              {savingRaw ? "Saving..." : "Save mcp.json"}
            </button>
            <button type="button" className="btn-ghost" onClick={() => setRawJsonOpen(false)}>
              Cancel
            </button>
          </div>
        </div>
      )}

      {/* Add / Edit MCP Server Form */}
      {formOpen && (
        <form className="kb-drawer" onSubmit={handleSaveForm}>
          <div className="kb-drawer-head">
            <strong>{form.originalId ? `Edit MCP Server: ${form.originalId}` : "Add MCP Server"}</strong>
            <button type="button" className="btn-ghost btn-xs" onClick={() => setFormOpen(false)}>
              Close
            </button>
          </div>

          {!form.originalId && (
            <div className="mcp-presets-row">
              <span className="field-label">Quick Presets:</span>
              {MCP_PRESETS.map((preset) => (
                <button
                  key={preset.label}
                  type="button"
                  className="btn-ghost btn-xs"
                  onClick={() =>
                    setForm({
                      ...EMPTY_FORM,
                      ...preset.data,
                    })
                  }
                >
                  + {preset.label}
                </button>
              ))}
            </div>
          )}

          <div className="kb-form-grid">
            <div className="studio-selector-group" style={{ flex: 1 }}>
              <label className="field-label">Server Name (ID)</label>
              <input
                type="text"
                placeholder="e.g., github, filesystem, jira"
                value={form.name}
                onChange={(e) => setForm((p) => ({ ...p, name: e.target.value }))}
                required
              />
            </div>

            <div className="studio-selector-group">
              <label className="field-label">Transport</label>
              <select
                value={form.transport}
                onChange={(e) =>
                  setForm((p) => ({
                    ...p,
                    transport: e.target.value as "stdio" | "http" | "sse",
                  }))
                }
              >
                <option value="stdio">Local Stdio (command + args)</option>
                <option value="http">Remote Streamable HTTP (URL)</option>
                <option value="sse">Remote SSE (URL)</option>
              </select>
            </div>

            <div className="studio-selector-group">
              <label className="field-label">Category</label>
              <input
                type="text"
                placeholder="dev / browser / data / remote"
                value={form.category}
                onChange={(e) => setForm((p) => ({ ...p, category: e.target.value }))}
              />
            </div>
          </div>

          <div className="studio-selector-group">
            <label className="field-label">Description</label>
            <input
              type="text"
              placeholder="What tools or capabilities this MCP server provides..."
              value={form.description}
              onChange={(e) => setForm((p) => ({ ...p, description: e.target.value }))}
            />
          </div>

          {form.transport === "stdio" ? (
            <>
              <div className="kb-form-grid">
                <div className="studio-selector-group">
                  <label className="field-label">Command</label>
                  <input
                    type="text"
                    placeholder="npx / uvx / node / python"
                    value={form.command}
                    onChange={(e) => setForm((p) => ({ ...p, command: e.target.value }))}
                    required
                  />
                </div>
                <div className="studio-selector-group" style={{ flex: 1 }}>
                  <label className="field-label">Working Directory (optional)</label>
                  <input
                    type="text"
                    placeholder="Leave blank for active workspace"
                    value={form.cwd}
                    onChange={(e) => setForm((p) => ({ ...p, cwd: e.target.value }))}
                  />
                </div>
              </div>
              <div className="kb-form-grid">
                <div className="studio-selector-group" style={{ flex: 1 }}>
                  <label className="field-label">Arguments (one per line or space-separated)</label>
                  <textarea
                    className="kb-textarea"
                    rows={3}
                    placeholder={"-y\n@modelcontextprotocol/server-github"}
                    value={form.argsText}
                    onChange={(e) => setForm((p) => ({ ...p, argsText: e.target.value }))}
                  />
                </div>
                <div className="studio-selector-group" style={{ flex: 1 }}>
                  <label className="field-label">
                    Environment Variables (<code>KEY=VALUE</code>, supports <code>{"${env:VAR}"}</code>)
                  </label>
                  <textarea
                    className="kb-textarea"
                    rows={3}
                    placeholder={"GITHUB_PERSONAL_ACCESS_TOKEN=${env:GITHUB_TOKEN}"}
                    value={form.envText}
                    onChange={(e) => setForm((p) => ({ ...p, envText: e.target.value }))}
                  />
                </div>
              </div>
            </>
          ) : (
            <div className="kb-form-grid">
              <div className="studio-selector-group" style={{ flex: 1 }}>
                <label className="field-label">Endpoint URL</label>
                <input
                  type="url"
                  placeholder="https://mcp.example.com/mcp"
                  value={form.url}
                  onChange={(e) => setForm((p) => ({ ...p, url: e.target.value }))}
                  required
                />
              </div>
              <div className="studio-selector-group" style={{ flex: 1 }}>
                <label className="field-label">
                  HTTP Headers (<code>Header: Value</code>, supports <code>{"${env:VAR}"}</code>)
                </label>
                <textarea
                  className="kb-textarea"
                  rows={3}
                  placeholder={"Authorization: Bearer ${env:MY_API_KEY}"}
                  value={form.headersText}
                  onChange={(e) => setForm((p) => ({ ...p, headersText: e.target.value }))}
                />
              </div>
            </div>
          )}

          <div className="kb-drawer-footer">
            <label className="kb-checkbox-label">
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(e) => setForm((p) => ({ ...p, enabled: e.target.checked }))}
              />
              <span>Enabled by default for new threads</span>
            </label>
            <div className="btn-row">
              <button type="submit" className="btn-primary" disabled={savingForm || !form.name.trim()}>
                {savingForm ? "Saving..." : form.originalId ? "Save Changes" : "Add MCP Server"}
              </button>
              <button type="button" className="btn-ghost" onClick={() => setFormOpen(false)}>
                Cancel
              </button>
            </div>
          </div>
        </form>
      )}

      {metrics && (
        <section className="eval-summary-row">
          <div className="eval-metric">
            <span className="muted">Total Runs</span>
            <strong>{metrics.total_runs}</strong>
          </div>
          <div className="eval-metric">
            <span className="muted">Completed / Failed</span>
            <strong>
              {metrics.completed} / {metrics.failed}
            </strong>
          </div>
          <div className="eval-metric">
            <span className="muted">Dry Runs</span>
            <strong>{metrics.dry_runs}</strong>
          </div>
          <div className="eval-metric">
            <span className="muted">Avg Latency</span>
            <strong>
              {metrics.avg_duration_ms > 0
                ? `${(metrics.avg_duration_ms / 1000).toFixed(1)}s`
                : "—"}
            </strong>
          </div>
          <div className="eval-metric">
            <span className="muted">Approval Rate</span>
            <strong>
              {metrics.approval_rate_pct !== null
                ? `${metrics.approval_rate_pct}% (${metrics.decided_approvals})`
                : "—"}
            </strong>
          </div>
        </section>
      )}

      <section className="memory-section">
        <div className="section-label">CONFIGURED MCP SERVERS ({integrations.length})</div>
        {integrations.length === 0 ? (
          <div className="empty-state-box">
            No MCP servers configured yet. Click <strong>+ Add MCP Server</strong> or <strong>Edit mcp.json</strong> to connect tools.
          </div>
        ) : (
          <div className="mcp-grid">
            {integrations.map((item) => {
              const tools = item.tools ?? [];
              const toolsExpanded = Boolean(expandedToolsIds[item.id]);
              const transport = (item.transport_type || "stdio").toUpperCase();
              return (
                <div key={item.id} className="mcp-card">
                  <div className="mcp-card-top">
                    <div style={{ minWidth: 0 }}>
                      <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                        <strong>{item.name}</strong>
                        <span className="kb-mini-tag">{transport}</span>
                      </div>
                      <div className="meta-line" style={{ marginTop: 3 }}>
                        <span>{item.category}</span>
                        <span>·</span>
                        <span className={`status-text status-mcp-${item.status}`}>
                          {item.status.replace("_", " ")}
                        </span>
                        {typeof item.latency_ms === "number" && (
                          <>
                            <span>·</span>
                            <span>{item.latency_ms}ms</span>
                          </>
                        )}
                      </div>
                    </div>
                    <button
                      type="button"
                      className={item.enabled ? "btn-secondary btn-xs" : "btn-ghost btn-xs"}
                      onClick={() => void handleToggle(item)}
                    >
                      {item.enabled ? "Enabled" : "Disabled"}
                    </button>
                  </div>

                  <p className="agent-desc">{item.description}</p>

                  <div className="mcp-command-preview mono-id">
                    {item.transport_type === "http" || item.transport_type === "sse"
                      ? item.url
                      : `${item.command} ${(item.args ?? []).join(" ")}`.trim()}
                  </div>

                  {((item.env_vars && item.env_vars.length > 0) ||
                    (item.header_keys && item.header_keys.length > 0)) && (
                    <div className="meta-line" style={{ marginTop: 6 }}>
                      {item.env_vars.length > 0 && <span>Env: {item.env_vars.join(", ")}</span>}
                      {item.header_keys && item.header_keys.length > 0 && (
                        <span>Headers: {item.header_keys.join(", ")}</span>
                      )}
                    </div>
                  )}

                  <div className="mcp-health">{item.health_detail}</div>

                  {tools.length > 0 && (
                    <div className="mcp-tools-block">
                      <button
                        type="button"
                        className="kb-inline-link"
                        onClick={() =>
                          setExpandedToolsIds((prev) => ({
                            ...prev,
                            [item.id]: !prev[item.id],
                          }))
                        }
                      >
                        {toolsExpanded ? "▾" : "▸"} Discovered Tools ({tools.length})
                      </button>
                      {toolsExpanded && (
                        <div className="mcp-tools-list">
                          {tools.map((t) => (
                            <div key={t.name} className="mcp-tool-item">
                              <code>{t.name}</code>
                              {t.description && (
                                <span className="muted"> — {t.description}</span>
                              )}
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  )}

                  <div className="mcp-footer">
                    <div className="btn-row">
                      <button
                        type="button"
                        className="btn-ghost btn-xs"
                        onClick={() => openEditForm(item)}
                      >
                        Edit
                      </button>
                      {confirmDeleteId === item.id ? (
                        <>
                          <button
                            type="button"
                            className="btn-danger-ghost btn-xs"
                            onClick={() => void handleDelete(item.id)}
                          >
                            Confirm
                          </button>
                          <button
                            type="button"
                            className="btn-ghost btn-xs"
                            onClick={() => setConfirmDeleteId(null)}
                          >
                            Cancel
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          className="btn-danger-ghost btn-xs"
                          onClick={() => void handleDelete(item.id)}
                        >
                          Remove
                        </button>
                      )}
                    </div>
                    <button
                      type="button"
                      className="btn-secondary btn-xs"
                      disabled={checkingId === item.id || !item.enabled}
                      onClick={() => void handleCheck(item.id)}
                    >
                      {checkingId === item.id ? "Probing..." : "Test Connection"}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </section>

      <section className="memory-section">
        <div className="section-label">RUN EVALUATOR &amp; DRY-RUN REPLAY ({runs.length})</div>
        {runs.length === 0 ? (
          <div className="empty-state-box">
            No runs recorded yet. Trigger an agent to benchmark steps, latency, and dry-run replay accuracy.
          </div>
        ) : (
          <div className="eval-table">
            {runs.slice(0, 15).map((r) => (
              <div key={r.id} className="eval-row">
                <div className="eval-row-main">
                  <strong>{r.agent_id}</strong>
                  <span className={`status-text status-text-${r.status}`}>
                    {r.status.replace("_", " ")}
                  </span>
                  <span className="muted">
                    {r.trigger_source} · {r.steps_taken} steps
                    {typeof r.duration_ms === "number" ? ` · ${(r.duration_ms / 1000).toFixed(1)}s` : ""}
                    {r.dry_run ? " · dry run" : ""}
                  </span>
                </div>
                <button
                  type="button"
                  className="btn-secondary btn-xs"
                  disabled={replayingRunId === r.id}
                  onClick={() => void handleReplay(r.id)}
                >
                  {replayingRunId === r.id ? "Replaying..." : "Replay (Dry Run)"}
                </button>
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
};
