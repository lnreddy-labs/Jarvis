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
  metrics?: EvaluatorMetrics | null;
  runs?: RunRecord[];
  replayingRunId?: string | null;
  onRefresh: () => Promise<void>;
  onReplayRun?: (runId: string) => Promise<void>;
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
      description: "Read and manage workspace files",
    },
  },
  {
    label: "GitHub",
    data: {
      name: "github",
      transport: "stdio",
      command: "npx",
      argsText: "-y\n@modelcontextprotocol/server-github",
      envText: "GITHUB_PERSONAL_ACCESS_TOKEN=${secret:GITHUB_TOKEN}",
      category: "dev",
      description: "Repositories, issues, and pull requests",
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
      headersText: "Authorization: Bearer ${secret:MCP_API_TOKEN}",
      category: "remote",
      description: "Remote Streamable HTTP endpoint",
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

function hasRedactedValue(map: Record<string, string> | undefined): boolean {
  if (!map) return false;
  return Object.values(map).some((v) => v.includes("[REDACTED]"));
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

function getEndpointSummary(item: McpIntegration): string {
  if (item.transport_type === "http" || item.transport_type === "sse") {
    return item.url || "";
  }
  return `${item.command || ""} ${(item.args ?? []).join(" ")}`.trim();
}

function getStatusTone(item: McpIntegration): "ok" | "warn" | "err" | "off" {
  if (!item.enabled || item.status === "disabled") return "off";
  if (item.status === "error") return "err";
  if (item.status === "needs_config") return "warn";
  return "ok";
}

function getQuietHealthNote(item: McpIntegration): string | null {
  if (!item.enabled) return null;
  if (item.status === "error" || item.status === "needs_config") {
    return item.health_detail || null;
  }
  if (item.status === "connected") {
    const parts: string[] = [];
    if (item.tools && item.tools.length > 0) {
      parts.push(`${item.tools.length} tool${item.tools.length === 1 ? "" : "s"}`);
    }
    if (typeof item.latency_ms === "number") {
      parts.push(`${item.latency_ms}ms`);
    }
    return parts.length > 0 ? parts.join(" · ") : "Connected";
  }
  return null;
}

export const IntegrationsPanel: React.FC<IntegrationsPanelProps> = ({
  integrations,
  onRefresh,
}) => {
  const [checkingId, setCheckingId] = useState<string | null>(null);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [configPath, setConfigPath] = useState<string>("./data/mcp.json");
  const [rawJsonOpen, setRawJsonOpen] = useState(false);
  const [rawJsonText, setRawJsonText] = useState("");
  const [savingRaw, setSavingRaw] = useState(false);

  const [formOpen, setFormOpen] = useState(false);
  const [form, setForm] = useState<McpFormState>(EMPTY_FORM);
  const [showAdvanced, setShowAdvanced] = useState(false);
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

  useEffect(() => {
    if (!formOpen && !rawJsonOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setFormOpen(false);
        setRawJsonOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [formOpen, rawJsonOpen]);

  const enabledCount = integrations.filter((i) => i.enabled).length;

  const openAddForm = (preset?: Partial<McpFormState>) => {
    const next = preset ? { ...EMPTY_FORM, ...preset } : EMPTY_FORM;
    setForm(next);
    setShowAdvanced(Boolean(next.envText || next.cwd || next.headersText || next.description));
    setRawJsonOpen(false);
    setFormOpen(true);
    setFeedback(null);
  };

  const openEditForm = (item: McpIntegration) => {
    const next = integrationToForm(item);
    setForm(next);
    setShowAdvanced(Boolean(next.envText || next.cwd || next.headersText || next.description));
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
        setFeedback({ kind: "ok", text: `Updated ${payload.name}.` });
      } else {
        await jarvisClient.createMcpIntegration(payload);
        setFeedback({ kind: "ok", text: `Added ${payload.name}.` });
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
        text: `Saved ${res.servers.length} server${res.servers.length === 1 ? "" : "s"} to mcp.json.`,
      });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setSavingRaw(false);
    }
  };

  const handleToggle = async (item: McpIntegration) => {
    if (togglingId === item.id) return;
    setTogglingId(item.id);
    setFeedback(null);
    try {
      await jarvisClient.toggleMcpIntegration(item.id, !item.enabled);
      await onRefresh();
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setTogglingId(null);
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
      setFeedback({ kind: "ok", text: `Removed ${id}.` });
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

  return (
    <div className="workspace-view mcp-view">
      <div className="mcp-shell">
        <header className="mcp-header">
          <div className="mcp-header-text">
            <h2>MCP Servers</h2>
            <p className="mcp-subtitle">
              {integrations.length === 0
                ? "Connect external tools via mcp.json"
                : `${enabledCount} of ${integrations.length} active`}
            </p>
          </div>
          <div className="mcp-header-actions">
            <button
              type="button"
              className="btn-ghost btn-sm"
              onClick={() => void openRawJsonEditor()}
              title={configPath}
            >
              mcp.json
            </button>
            <button
              type="button"
              className="btn-primary btn-sm"
              onClick={() => openAddForm()}
            >
              + Add server
            </button>
          </div>
        </header>

        {feedback && (
          <div
            className={`mcp-toast ${feedback.kind === "ok" ? "mcp-toast-ok" : "mcp-toast-err"}`}
            role="status"
          >
            <span>{feedback.text}</span>
            <button
              type="button"
              className="mcp-toast-close"
              aria-label="Dismiss"
              onClick={() => setFeedback(null)}
            >
              ×
            </button>
          </div>
        )}

        {integrations.length === 0 ? (
          <div className="mcp-empty">
            <p className="mcp-empty-title">No MCP servers yet</p>
            <p className="mcp-empty-sub">
              Add a local stdio command or remote HTTP server, or start from a template.
            </p>
            <div className="mcp-empty-presets">
              {MCP_PRESETS.map((preset) => (
                <button
                  key={preset.label}
                  type="button"
                  className="mcp-preset-chip"
                  onClick={() => openAddForm(preset.data)}
                >
                  + {preset.label}
                </button>
              ))}
            </div>
          </div>
        ) : (
          <div className="mcp-list" role="list">
            {integrations.map((item) => {
              const tools = item.tools ?? [];
              const toolsExpanded = Boolean(expandedToolsIds[item.id]);
              const transport = (item.transport_type || "stdio").toLowerCase();
              const endpoint = getEndpointSummary(item);
              const tone = getStatusTone(item);
              const note = getQuietHealthNote(item);
              const isChecking = checkingId === item.id;
              const isToggling = togglingId === item.id;
              const hasRedacted = hasRedactedValue(item.env) || hasRedactedValue(item.headers);

              return (
                <div
                  key={item.id}
                  role="listitem"
                  className={`mcp-row ${item.enabled ? "" : "is-disabled"}`}
                >
                  <div className="mcp-row-main">
                    <div className="mcp-row-left">
                      <span
                        className={`mcp-dot mcp-dot-${tone}`}
                        title={item.status.replace("_", " ")}
                        aria-hidden="true"
                      />
                      <div className="mcp-row-info">
                        <div className="mcp-row-title-line">
                          <span className="mcp-row-name">{item.name}</span>
                          <span className="mcp-transport-pill">{transport}</span>
                          {hasRedacted && (
                            <span
                              className="mcp-redacted-pill"
                              title="Inline secret values are redacted by the API. Reference encrypted secrets with ${secret:NAME} in Settings → Secrets."
                            >
                              Secret redacted
                            </span>
                          )}
                          {note && (
                            <span
                              className={`mcp-note ${
                                tone === "err"
                                  ? "is-err"
                                  : tone === "warn"
                                    ? "is-warn"
                                    : ""
                              }`}
                            >
                              {note}
                            </span>
                          )}
                        </div>
                        {endpoint && (
                          <div className="mcp-row-cmd" title={endpoint}>
                            {endpoint}
                          </div>
                        )}
                      </div>
                    </div>

                    <div className="mcp-row-right">
                      {tools.length > 0 && (
                        <button
                          type="button"
                          className="mcp-action-btn"
                          onClick={() =>
                            setExpandedToolsIds((prev) => ({
                              ...prev,
                              [item.id]: !prev[item.id],
                            }))
                          }
                        >
                          {tools.length} tool{tools.length === 1 ? "" : "s"}
                        </button>
                      )}
                      <button
                        type="button"
                        className="mcp-action-btn"
                        disabled={isChecking || !item.enabled}
                        onClick={() => void handleCheck(item.id)}
                        title="Test connection and discover tools"
                      >
                        {isChecking ? "Testing…" : "Test"}
                      </button>
                      <button
                        type="button"
                        className="mcp-action-btn"
                        onClick={() => openEditForm(item)}
                      >
                        Edit
                      </button>
                      {confirmDeleteId === item.id ? (
                        <span className="mcp-confirm-group">
                          <button
                            type="button"
                            className="mcp-action-btn is-danger"
                            onClick={() => void handleDelete(item.id)}
                          >
                            Delete
                          </button>
                          <button
                            type="button"
                            className="mcp-action-btn"
                            onClick={() => setConfirmDeleteId(null)}
                          >
                            Cancel
                          </button>
                        </span>
                      ) : (
                        <button
                          type="button"
                          className="mcp-action-btn is-danger-hover"
                          onClick={() => void handleDelete(item.id)}
                        >
                          Remove
                        </button>
                      )}

                      <button
                        type="button"
                        role="switch"
                        aria-checked={item.enabled}
                        aria-label={`${item.enabled ? "Disable" : "Enable"} ${item.name}`}
                        disabled={isToggling}
                        className={`mcp-switch ${item.enabled ? "is-on" : ""}`}
                        onClick={() => void handleToggle(item)}
                      >
                        <span className="mcp-switch-thumb" />
                      </button>
                    </div>
                  </div>

                  {tools.length > 0 && toolsExpanded && (
                    <div className="mcp-row-tools">
                      {tools.map((t) => (
                        <div key={t.name} className="mcp-row-tool-chip" title={t.description || t.name}>
                          <code>{t.name}</code>
                          {t.description && <span>{t.description}</span>}
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Focused Modal: Add / Edit MCP Server */}
      {formOpen && (
        <div
          className="mcp-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={form.originalId ? `Edit ${form.originalId}` : "Add MCP server"}
          onClick={() => setFormOpen(false)}
        >
          <form
            className="mcp-modal"
            onClick={(e) => e.stopPropagation()}
            onSubmit={handleSaveForm}
          >
            <div className="mcp-modal-head">
              <h3>{form.originalId ? `Edit ${form.originalId}` : "Add MCP server"}</h3>
              <button
                type="button"
                className="mcp-modal-close"
                aria-label="Close"
                onClick={() => setFormOpen(false)}
              >
                ×
              </button>
            </div>

            {!form.originalId && (
              <div className="mcp-modal-presets">
                {MCP_PRESETS.map((preset) => (
                  <button
                    key={preset.label}
                    type="button"
                    className="mcp-preset-chip"
                    onClick={() => {
                      const next = { ...EMPTY_FORM, ...preset.data };
                      setForm(next);
                      setShowAdvanced(
                        Boolean(next.envText || next.cwd || next.headersText)
                      );
                    }}
                  >
                    {preset.label}
                  </button>
                ))}
              </div>
            )}

            <div className="mcp-modal-body">
              <div className="mcp-field-row">
                <div className="mcp-field" style={{ flex: 1 }}>
                  <label>Name</label>
                  <input
                    type="text"
                    placeholder="github, filesystem, linear…"
                    value={form.name}
                    onChange={(e) => setForm((p) => ({ ...p, name: e.target.value }))}
                    autoFocus
                    required
                  />
                </div>
                <div className="mcp-field" style={{ width: 150 }}>
                  <label>Transport</label>
                  <select
                    value={form.transport}
                    onChange={(e) =>
                      setForm((p) => ({
                        ...p,
                        transport: e.target.value as "stdio" | "http" | "sse",
                      }))
                    }
                  >
                    <option value="stdio">Stdio</option>
                    <option value="http">HTTP</option>
                    <option value="sse">SSE</option>
                  </select>
                </div>
              </div>

              {form.transport === "stdio" ? (
                <>
                  <div className="mcp-field">
                    <label>Command</label>
                    <input
                      type="text"
                      placeholder="npx, uvx, node, python…"
                      value={form.command}
                      onChange={(e) => setForm((p) => ({ ...p, command: e.target.value }))}
                      required
                    />
                  </div>
                  <div className="mcp-field">
                    <label>Arguments</label>
                    <textarea
                      rows={3}
                      placeholder={"-y\n@modelcontextprotocol/server-github"}
                      value={form.argsText}
                      onChange={(e) => setForm((p) => ({ ...p, argsText: e.target.value }))}
                      spellCheck={false}
                    />
                  </div>
                </>
              ) : (
                <div className="mcp-field">
                  <label>Endpoint URL</label>
                  <input
                    type="url"
                    placeholder="https://mcp.example.com/mcp"
                    value={form.url}
                    onChange={(e) => setForm((p) => ({ ...p, url: e.target.value }))}
                    required
                  />
                </div>
              )}

              <button
                type="button"
                className="mcp-advanced-toggle"
                onClick={() => setShowAdvanced((v) => !v)}
              >
                {showAdvanced ? "▾ Hide advanced" : "▸ Env, headers & options"}
              </button>

              {showAdvanced && (
                <div className="mcp-advanced-fields">
                  {form.transport === "stdio" ? (
                    <>
                      <div className="mcp-field">
                        <label>
                          Environment variables{" "}
                          <span>
                            (KEY=VALUE, supports {"${secret:NAME}"} &amp; {"${env:VAR}"})
                          </span>
                        </label>
                        <textarea
                          rows={2}
                          placeholder="GITHUB_PERSONAL_ACCESS_TOKEN=${secret:GITHUB_TOKEN}"
                          value={form.envText}
                          onChange={(e) => setForm((p) => ({ ...p, envText: e.target.value }))}
                          spellCheck={false}
                        />
                        <span className="mcp-field-hint">
                          Store tokens in <strong>Settings → Secrets</strong> and reference them as{" "}
                          <code>{"${secret:NAME}"}</code>.
                        </span>
                        {form.envText.includes("[REDACTED]") && (
                          <span className="mcp-redacted-notice">
                            <code>[REDACTED]</code> hides an inline secret returned by the API.
                            Replace with <code>{"${secret:NAME}"}</code> or paste a new value to
                            update it.
                          </span>
                        )}
                      </div>
                      <div className="mcp-field">
                        <label>Working directory</label>
                        <input
                          type="text"
                          placeholder="Default workspace"
                          value={form.cwd}
                          onChange={(e) => setForm((p) => ({ ...p, cwd: e.target.value }))}
                        />
                      </div>
                    </>
                  ) : (
                    <div className="mcp-field">
                      <label>
                        Headers{" "}
                        <span>
                          (Header: Value, supports {"${secret:NAME}"} &amp; {"${env:VAR}"})
                        </span>
                      </label>
                      <textarea
                        rows={2}
                        placeholder="Authorization: Bearer ${secret:MCP_API_TOKEN}"
                        value={form.headersText}
                        onChange={(e) => setForm((p) => ({ ...p, headersText: e.target.value }))}
                        spellCheck={false}
                      />
                      <span className="mcp-field-hint">
                        Store tokens in <strong>Settings → Secrets</strong> and reference them as{" "}
                        <code>{"${secret:NAME}"}</code>.
                      </span>
                      {form.headersText.includes("[REDACTED]") && (
                        <span className="mcp-redacted-notice">
                          <code>[REDACTED]</code> hides an inline header value returned by the API.
                          Replace with <code>{"${secret:NAME}"}</code> or paste a new value to
                          update it.
                        </span>
                      )}
                    </div>
                  )}
                  <div className="mcp-field">
                    <label>Description</label>
                    <input
                      type="text"
                      placeholder="Optional short note"
                      value={form.description}
                      onChange={(e) => setForm((p) => ({ ...p, description: e.target.value }))}
                    />
                  </div>
                </div>
              )}
            </div>

            <div className="mcp-modal-foot">
              <label className="mcp-check-inline">
                <input
                  type="checkbox"
                  checked={form.enabled}
                  onChange={(e) => setForm((p) => ({ ...p, enabled: e.target.checked }))}
                />
                <span>Enabled</span>
              </label>
              <div className="mcp-modal-actions">
                <button
                  type="button"
                  className="btn-ghost btn-sm"
                  onClick={() => setFormOpen(false)}
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  className="btn-primary btn-sm"
                  disabled={savingForm || !form.name.trim()}
                >
                  {savingForm ? "Saving…" : form.originalId ? "Save" : "Add server"}
                </button>
              </div>
            </div>
          </form>
        </div>
      )}

      {/* Focused Modal: Raw mcp.json Editor */}
      {rawJsonOpen && (
        <div
          className="mcp-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="Edit mcp.json"
          onClick={() => setRawJsonOpen(false)}
        >
          <div
            className="mcp-modal mcp-modal-wide"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="mcp-modal-head">
              <div>
                <h3>mcp.json</h3>
                <p className="mcp-modal-path">{configPath}</p>
              </div>
              <button
                type="button"
                className="mcp-modal-close"
                aria-label="Close"
                onClick={() => setRawJsonOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="mcp-modal-body">
              <textarea
                className="mcp-json-editor"
                value={rawJsonText}
                onChange={(e) => setRawJsonText(e.target.value)}
                spellCheck={false}
              />
            </div>
            <div className="mcp-modal-foot">
              <span className="mcp-modal-hint">
                Supports <code>{"${secret:NAME}"}</code> (encrypted vault) and{" "}
                <code>{"${env:VAR}"}</code> placeholders
              </span>
              <div className="mcp-modal-actions">
                <button
                  type="button"
                  className="btn-ghost btn-sm"
                  onClick={() => setRawJsonOpen(false)}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  className="btn-primary btn-sm"
                  disabled={savingRaw}
                  onClick={() => void handleSaveRawJson()}
                >
                  {savingRaw ? "Saving…" : "Save"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
