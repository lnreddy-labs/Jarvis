import React, { useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../../api";
import { AgentStudio } from "../../components/AgentStudio";
import { MemoryPanel } from "../../components/MemoryPanel";
import { emitToast } from "../../lib/toast";
import { formatCompactNumber } from "../../lib/usage";
import { chatActions, useChatStore } from "../../state/chatStore";
import { selectAvailableModels, useConnectionStore } from "../../state/connectionStore";
import { useMissionsStore } from "../../state/missionsStore";
import { navigationActions, useNavigationStore } from "../../state/navigationStore";
import { selectBudgetsEnabled, useSettingsStore } from "../../state/settingsStore";
import { useWorkforceStore, workforceActions } from "../../state/workforceStore";
import type {
  AgentSummary,
  AutonomyTier,
  SpecialistTemplateRecord,
  WorkforceSubTab,
} from "../../types/jarvis";
import { GuidedSpecialistDrawer } from "./GuidedSpecialistDrawer";
import "./CalmWorkforce.css";

const TIER_OPTIONS: Array<{ value: AutonomyTier; label: string; hint: string }> = [
  {
    value: "observe",
    label: "Observe",
    hint: "Read-only — inspects and reports; mutations are denied.",
  },
  {
    value: "recommend",
    label: "Recommend",
    hint: "Pauses for your approval before mutating files or running side-effecting tools.",
  },
  {
    value: "execute",
    label: "Execute",
    hint: "Runs autonomously within its scoped tools and policies.",
  },
];

function formatTierLabel(tier?: AutonomyTier | null): string {
  const normalized = tier ?? "recommend";
  return normalized.charAt(0).toUpperCase() + normalized.slice(1);
}

function formatYamlValue(val: string): string {
  const cleaned = val.replace(/\r?\n/g, " ").trim();
  if (!cleaned) return '""';
  if (/[:#{}[\],&*?|<>=!%@`"'\\]/.test(cleaned) || /^\s|\s$/.test(cleaned)) {
    return JSON.stringify(cleaned);
  }
  return cleaned;
}

function patchFrontmatter(
  raw: string,
  updates: {
    enabled?: boolean;
    name?: string;
    description?: string;
    mcp_servers?: string[];
  }
): string {
  const lineEnding = raw.includes("\r\n") ? "\r\n" : "\n";
  const normalized = raw.replace(/\r\n/g, "\n");
  if (!normalized.startsWith("---\n")) {
    return raw;
  }
  const rest = normalized.slice(4);
  const closeIdx = rest.search(/^---\s*$/m);
  if (closeIdx === -1) {
    return raw;
  }
  let fm = rest.slice(0, closeIdx);
  const after = rest.slice(closeIdx);

  const upsertScalar = (key: string, formatted: string) => {
    const re = new RegExp(`^${key}:.*$`, "m");
    if (re.test(fm)) {
      fm = fm.replace(re, `${key}: ${formatted}`);
    } else {
      fm = `${fm.replace(/\n?$/, "\n")}${key}: ${formatted}\n`;
    }
  };

  if (typeof updates.enabled === "boolean") {
    upsertScalar("enabled", updates.enabled ? "true" : "false");
  }
  if (typeof updates.name === "string" && updates.name.trim()) {
    upsertScalar("name", formatYamlValue(updates.name));
  }
  if (typeof updates.description === "string") {
    upsertScalar("description", formatYamlValue(updates.description));
  }
  if (Array.isArray(updates.mcp_servers)) {
    const listYaml =
      updates.mcp_servers.length === 0
        ? "mcp_servers: []"
        : `mcp_servers:\n${updates.mcp_servers
            .map((s) => `  - ${formatYamlValue(s)}`)
            .join("\n")}`;
    const blockRe = /^mcp_servers:[^\n]*(?:\n[ \t]+-[^\n]*)*/m;
    if (blockRe.test(fm)) {
      fm = fm.replace(blockRe, listYaml);
    } else {
      fm = `${fm.replace(/\n?$/, "\n")}${listYaml}\n`;
    }
  }

  const rebuilt = `---\n${fm}${after}`;
  return lineEnding === "\r\n" ? rebuilt.replace(/\n/g, "\r\n") : rebuilt;
}

export const WorkforceSurface: React.FC = () => {
  const { workforceSubTab, studioSelectedAgentId, memoryInitialPath, memoryPathNonce } =
    useNavigationStore();
  const { agents, templates, integrations, memories, kbRevision } = useWorkforceStore();
  const threads = useChatStore((s) => s.threads);
  const automations = useMissionsStore((s) => s.automations);
  const providersStatus = useConnectionStore((s) => s.providersStatus);
  const budgetsEnabled = useSettingsStore(selectBudgetsEnabled);

  const [specialistMode, setSpecialistMode] = useState<"roster" | "studio">(
    studioSelectedAgentId ? "studio" : "roster"
  );
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);
  const [templatePickerOpen, setTemplatePickerOpen] = useState(false);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [drawerTemplate, setDrawerTemplate] = useState<SpecialistTemplateRecord | null>(null);

  const [updatingTierId, setUpdatingTierId] = useState<string | null>(null);
  const [togglingEnabledId, setTogglingEnabledId] = useState<string | null>(null);

  // Inline quick config editing inside Slide-Over Detail Drawer
  const [editingConfig, setEditingConfig] = useState(false);
  const [editName, setEditName] = useState("");
  const [editDesc, setEditDesc] = useState("");
  const [editMcps, setEditMcps] = useState<string[]>([]);
  const [savingConfig, setSavingConfig] = useState(false);

  const availableModels = useMemo(
    () => selectAvailableModels(providersStatus),
    [providersStatus]
  );

  useEffect(() => {
    void workforceActions.refreshAgents();
    void workforceActions.refreshTemplates();
  }, []);

  useEffect(() => {
    if (studioSelectedAgentId) {
      setSpecialistMode("studio");
      setSelectedAgentId(null);
    }
  }, [studioSelectedAgentId]);

  // Support legacy deep-links to workforceSubTab === "templates" by opening the
  // Starter Template picker inside + New Specialist and normalizing to Specialists.
  useEffect(() => {
    if (workforceSubTab === "templates") {
      setSpecialistMode("roster");
      setTemplatePickerOpen(true);
      navigationActions.openSurface("workforce", { subTab: "specialists" });
    }
  }, [workforceSubTab]);

  // Escape closes either the Detail Drawer or the Starter Template picker
  useEffect(() => {
    if (!selectedAgentId && !templatePickerOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (templatePickerOpen) {
        setTemplatePickerOpen(false);
      } else if (selectedAgentId) {
        setSelectedAgentId(null);
        setEditingConfig(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [selectedAgentId, templatePickerOpen]);

  const setSubTab = (next: WorkforceSubTab) => {
    if (next === "specialists") {
      setSpecialistMode("roster");
      navigationActions.openSurface("workforce", { subTab: "specialists", agentId: null });
      return;
    }
    navigationActions.openSurface("workforce", { subTab: next });
  };

  const jarvisAgent = useMemo(() => agents.find((a) => a.id === "jarvis") ?? null, [agents]);
  const specialists = useMemo(
    () => agents.filter((a) => a.id !== "jarvis" && !a.archived),
    [agents]
  );

  const selectedAgent = useMemo(
    () => (selectedAgentId ? specialists.find((a) => a.id === selectedAgentId) ?? null : null),
    [selectedAgentId, specialists]
  );

  const latestRunThreadId = useMemo(() => {
    if (!selectedAgent) return null;
    const auto = automations.find((a) => a.id === selectedAgent.id);
    const autoThreadId = auto?.last_run?.thread_id ?? null;
    const autoStartedAt = auto?.last_run?.started_at ?? "";

    const matchingThreads = threads
      .filter((t) => t.agent_id === selectedAgent.id && !t.is_main_stream)
      .sort((a, b) => (b.updated_at || "").localeCompare(a.updated_at || ""));

    const dryRunThread = matchingThreads.find((t) =>
      t.title.trim().toLowerCase().startsWith("[dry run]")
    );
    const newestThread = dryRunThread ?? matchingThreads[0] ?? null;

    if (autoThreadId && newestThread) {
      return (newestThread.updated_at || "") >= autoStartedAt ? newestThread.id : autoThreadId;
    }
    return newestThread?.id ?? autoThreadId;
  }, [selectedAgent, automations, threads]);

  const openStudioForAgent = (agentId: string) => {
    setSelectedAgentId(null);
    setEditingConfig(false);
    navigationActions.openSurface("workforce", {
      subTab: "specialists",
      agentId,
    });
    setSpecialistMode("studio");
  };

  const backToRoster = () => {
    setSpecialistMode("roster");
    navigationActions.openSurface("workforce", {
      subTab: "specialists",
      agentId: null,
    });
  };

  const openDetailDrawer = (agent: AgentSummary) => {
    setSelectedAgentId(agent.id);
    setEditingConfig(false);
  };

  const closeDetailDrawer = () => {
    setSelectedAgentId(null);
    setEditingConfig(false);
  };

  const handleChangeTier = async (agentId: string, tier: AutonomyTier) => {
    setUpdatingTierId(agentId);
    try {
      await workforceActions.updateAgentAutonomy(agentId, tier);
      emitToast({
        kind: "ok",
        title: `Updated ${agentId} autonomy`,
        detail: `Set to ${formatTierLabel(tier)}`,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not update autonomy tier",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setUpdatingTierId(null);
    }
  };

  const handleToggleEnabled = async (agent: AgentSummary) => {
    if (togglingEnabledId === agent.id) return;
    setTogglingEnabledId(agent.id);
    const nextEnabled = !agent.enabled;
    try {
      const rawResp = await jarvisClient.getAgentRaw(agent.id);
      const nextRaw = patchFrontmatter(rawResp.raw, { enabled: nextEnabled });
      await jarvisClient.saveAgent(agent.id, nextRaw);
      await workforceActions.refreshAgents();
      emitToast({
        kind: "ok",
        title: nextEnabled ? `${agent.name} enabled` : `${agent.name} paused`,
        detail: nextEnabled ? "Active in workforce" : "Excluded from triggers",
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not update specialist status",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setTogglingEnabledId(null);
    }
  };

  const beginInlineConfigEdit = (agent: AgentSummary) => {
    if (editingConfig) {
      setEditingConfig(false);
      return;
    }
    setEditName(agent.name);
    setEditDesc(agent.description || "");
    setEditMcps([...agent.mcp_servers]);
    setEditingConfig(true);
    if (integrations.length === 0) {
      void workforceActions.refreshIntegrations();
    }
  };

  const handleSaveInlineConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!selectedAgent || savingConfig || !editName.trim()) return;
    setSavingConfig(true);
    try {
      const rawResp = await jarvisClient.getAgentRaw(selectedAgent.id);
      const nextRaw = patchFrontmatter(rawResp.raw, {
        name: editName.trim(),
        description: editDesc.trim(),
        mcp_servers: editMcps,
      });
      await jarvisClient.saveAgent(selectedAgent.id, nextRaw);
      await workforceActions.refreshAgents();
      setEditingConfig(false);
      emitToast({
        kind: "ok",
        title: "Saved specialist config",
        detail: `@${selectedAgent.id}`,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not save specialist config",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setSavingConfig(false);
    }
  };

  const toggleEditMcp = (mcpId: string) => {
    setEditMcps((prev) =>
      prev.includes(mcpId) ? prev.filter((id) => id !== mcpId) : [...prev, mcpId]
    );
  };

  const launchFromTemplate = (tpl: SpecialistTemplateRecord | null) => {
    setTemplatePickerOpen(false);
    setDrawerTemplate(tpl);
    setDrawerOpen(true);
  };

  const isSpecialistsTab = workforceSubTab !== "knowledge";
  const selectedTier: AutonomyTier = selectedAgent?.autonomy_tier ?? "recommend";
  const activeTierMeta =
    TIER_OPTIONS.find((t) => t.value === selectedTier) ?? TIER_OPTIONS[1];

  return (
    <div className="sf-surface">
      <div className="sf-subbar wf-subbar">
        <div className="sf-subtabs" role="tablist" aria-label="Workforce sections">
          <button
            type="button"
            role="tab"
            aria-selected={isSpecialistsTab}
            className={`sf-subtab ${isSpecialistsTab ? "active" : ""}`}
            onClick={() => setSubTab("specialists")}
          >
            <span>Specialists</span>
            <span className="wf-tab-count">{specialists.length}</span>
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={workforceSubTab === "knowledge"}
            className={`sf-subtab ${workforceSubTab === "knowledge" ? "active" : ""}`}
            onClick={() => setSubTab("knowledge")}
          >
            Knowledge &amp; Playbooks
          </button>
        </div>

        <div className="sf-btn-group">
          {isSpecialistsTab && specialistMode === "studio" && (
            <div className="wf-studio-bar">
              <button type="button" className="wf-back-btn" onClick={backToRoster}>
                ← Back to Roster
              </button>
              <span className="wf-studio-badge">AGENT.md Studio</span>
            </div>
          )}

          {isSpecialistsTab && specialistMode === "roster" && (
            <button
              type="button"
              className="btn-primary btn-xs"
              onClick={() => setTemplatePickerOpen(true)}
            >
              + New Specialist
            </button>
          )}
        </div>
      </div>

      <div className="sf-body">
        {isSpecialistsTab && specialistMode === "roster" && (
          <div className="sf-scroll-page wf-scroll-page">
            {jarvisAgent && (
              <div className="wf-jarvis-hero">
                <div className="wf-jarvis-hero-left">
                  <div className="wf-jarvis-hero-title">
                    <span className="sf-status-dot sf-tone-ok" aria-hidden="true" />
                    <h3>Jarvis</h3>
                    <span className="wf-jarvis-sep" aria-hidden="true">
                      ·
                    </span>
                    <span className="wf-jarvis-role">Primary Orchestrator</span>
                  </div>
                  <p className="wf-jarvis-hero-desc">
                    {jarvisAgent.description ||
                      "Your single persistent AI chief-of-staff coordinating specialists, missions, and memory."}
                  </p>
                </div>
                <div className="wf-jarvis-hero-actions">
                  <button
                    type="button"
                    className="btn-primary btn-xs"
                    onClick={() => void chatActions.newChat("jarvis")}
                  >
                    Chat with Jarvis
                  </button>
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    title="Open Jarvis instructions in AGENT.md Studio"
                    onClick={() => openStudioForAgent("jarvis")}
                  >
                    Instructions
                  </button>
                </div>
              </div>
            )}

            <div className="wf-card-grid">
              {specialists.map((agent) => {
                const descText = agent.description || "Tool-scoped specialist.";
                const tierLabel = formatTierLabel(agent.autonomy_tier);
                const isSelected = selectedAgentId === agent.id;
                return (
                  <article
                    key={agent.id}
                    className={`wf-bot-card ${isSelected ? "is-selected" : ""}`}
                  >
                    <button
                      type="button"
                      className="wf-bot-card-hit"
                      aria-label={`Inspect ${agent.name} details`}
                      onClick={() => openDetailDrawer(agent)}
                    />
                    <div className="wf-bot-card-head">
                      <div className="wf-bot-card-title-row">
                        <span
                          className={`sf-status-dot ${
                            agent.draft
                              ? "sf-tone-warn"
                              : agent.enabled
                                ? "sf-tone-ok"
                                : "sf-tone-idle"
                          }`}
                          title={
                            agent.draft
                              ? "Draft (not activated)"
                              : agent.enabled
                                ? "Active"
                                : "Paused"
                          }
                          aria-hidden="true"
                        />
                        <strong className="wf-bot-card-name" title={agent.name}>
                          {agent.name}
                        </strong>
                      </div>
                      <span className="wf-bot-card-handle" title={`@${agent.id}`}>
                        @{agent.id}
                      </span>
                    </div>

                    <p className="wf-bot-card-desc" title={descText}>
                      {descText}
                    </p>

                    <div className="wf-bot-card-foot">
                      <span className="wf-bot-card-autonomy">
                        {tierLabel}
                        {agent.draft && (
                          <span className="wf-bot-card-autonomy-draft"> · Draft</span>
                        )}
                        {!agent.draft && !agent.enabled && " · Paused"}
                      </span>

                      <button
                        type="button"
                        className="wf-card-chat-btn"
                        onClick={(e) => {
                          e.stopPropagation();
                          void chatActions.newChat(agent.id);
                        }}
                      >
                        Chat
                      </button>
                    </div>
                  </article>
                );
              })}

              {specialists.length === 0 && (
                <div className="sf-empty-state">
                  No persistent specialists yet. Click <strong>+ New Specialist</strong> to pick a
                  starter template or build one from scratch.
                </div>
              )}
            </div>
          </div>
        )}

        {isSpecialistsTab && specialistMode === "studio" && (
          <AgentStudio
            agents={agents}
            initialAgentId={studioSelectedAgentId}
            providersStatus={providersStatus}
            integrations={integrations}
            availableModels={availableModels}
            onSaved={async () => {
              await workforceActions.refreshAgents();
            }}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            onChatWithAgent={async (agentId) => {
              await chatActions.newChat(agentId);
            }}
          />
        )}

        {workforceSubTab === "knowledge" && (
          <MemoryPanel
            agents={agents}
            memories={memories}
            kbRevision={kbRevision}
            onRefresh={async () => {
              await Promise.all([
                workforceActions.refreshMemories(),
                workforceActions.refreshAgents(),
              ]);
            }}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            initialPath={memoryInitialPath}
            pathNonce={memoryPathNonce}
          />
        )}
      </div>

      {/* Specialist Slide-Over Detail Drawer */}
      {selectedAgent && (
        <div
          className="wf-detail-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={`${selectedAgent.name} details`}
          onClick={(e) => {
            if (e.target === e.currentTarget) closeDetailDrawer();
          }}
        >
          <aside className="wf-detail-drawer">
            <div className="wf-detail-head">
              <div className="wf-detail-identity">
                <div className="wf-detail-title-row">
                  <span
                    className={`sf-status-dot ${
                      selectedAgent.draft
                        ? "sf-tone-warn"
                        : selectedAgent.enabled
                          ? "sf-tone-ok"
                          : "sf-tone-idle"
                    }`}
                    aria-hidden="true"
                  />
                  <h3>{selectedAgent.name}</h3>
                  {selectedAgent.draft && <span className="sf-mini-tag sf-tag-warn">Draft</span>}
                  {typeof selectedAgent.active_mission_count === "number" &&
                    selectedAgent.active_mission_count > 0 && (
                      <span className="sf-mini-tag sf-tag-live">
                        {selectedAgent.active_mission_count} active
                      </span>
                    )}
                </div>
                <span className="wf-detail-handle">@{selectedAgent.id}</span>
              </div>
              <button
                type="button"
                className="sf-modal-close"
                aria-label="Close specialist details"
                onClick={closeDetailDrawer}
              >
                ×
              </button>
            </div>

            <div className="wf-detail-body">
              {/* Enabled Toggle */}
              <div className="wf-toggle-row">
                <div className="wf-toggle-copy">
                  <span className="wf-toggle-title">
                    {selectedAgent.draft
                      ? "Draft specialist"
                      : selectedAgent.enabled
                        ? "Active"
                        : "Paused"}
                  </span>
                  <span className="wf-toggle-sub">
                    {selectedAgent.draft
                      ? "Not yet activated for scheduled triggers"
                      : selectedAgent.enabled
                        ? "Available for chat, delegation, and triggers"
                        : "Paused — triggers are disabled until re-enabled"}
                  </span>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={selectedAgent.enabled}
                  aria-label={`Toggle ${selectedAgent.name} enabled`}
                  className="wf-switch"
                  disabled={togglingEnabledId === selectedAgent.id}
                  onClick={() => void handleToggleEnabled(selectedAgent)}
                >
                  <span className="wf-switch-thumb" />
                </button>
              </div>

              {/* Description or Inline Quick Config Editor */}
              {!editingConfig ? (
                <div className="wf-detail-section">
                  <span className="wf-detail-label">Overview</span>
                  <p className="wf-detail-desc">
                    {selectedAgent.description || "Tool-scoped specialist."}
                  </p>
                </div>
              ) : (
                <form
                  className="wf-inline-config"
                  onSubmit={(e) => void handleSaveInlineConfig(e)}
                >
                  <span className="wf-detail-label">Quick Config</span>
                  <label className="sf-field">
                    <span>Name</span>
                    <input
                      type="text"
                      className="sf-input"
                      required
                      value={editName}
                      onChange={(e) => setEditName(e.target.value)}
                    />
                  </label>
                  <label className="sf-field">
                    <span>Description</span>
                    <textarea
                      className="sf-textarea"
                      rows={3}
                      value={editDesc}
                      onChange={(e) => setEditDesc(e.target.value)}
                    />
                  </label>
                  {integrations.length > 0 && (
                    <div className="sf-field">
                      <span>MCP Servers</span>
                      <div className="wf-detail-tags">
                        {integrations.map((mcp) => (
                          <button
                            key={mcp.id}
                            type="button"
                            className={`sf-chip-btn ${
                              editMcps.includes(mcp.id) ? "active" : ""
                            }`}
                            onClick={() => toggleEditMcp(mcp.id)}
                          >
                            {mcp.name}
                          </button>
                        ))}
                      </div>
                    </div>
                  )}
                  <div className="wf-inline-config-foot">
                    <button
                      type="button"
                      className="btn-ghost btn-xs"
                      onClick={() => setEditingConfig(false)}
                    >
                      Cancel
                    </button>
                    <button
                      type="submit"
                      className="btn-primary btn-xs"
                      disabled={savingConfig || !editName.trim()}
                    >
                      {savingConfig ? "Saving…" : "Save Config"}
                    </button>
                  </div>
                </form>
              )}

              {/* Autonomy Tier Selector */}
              <div className="wf-detail-section">
                <span className="wf-detail-label">Autonomy Tier</span>
                <div
                  className="wf-tier-group"
                  role="radiogroup"
                  aria-label={`Autonomy tier for ${selectedAgent.name}`}
                >
                  {TIER_OPTIONS.map((opt) => {
                    const active = selectedTier === opt.value;
                    return (
                      <button
                        key={opt.value}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        disabled={updatingTierId === selectedAgent.id}
                        className={`wf-tier-btn tier-${opt.value} ${active ? "is-active" : ""}`}
                        onClick={() => {
                          if (!active) {
                            void handleChangeTier(selectedAgent.id, opt.value);
                          }
                        }}
                      >
                        {opt.label}
                      </button>
                    );
                  })}
                </div>
                <p className="wf-tier-hint">{activeTierMeta.hint}</p>
              </div>

              {/* MCP Servers & Scoped Tools */}
              {(selectedAgent.archetype ||
                selectedAgent.mcp_servers.length > 0 ||
                selectedAgent.tools.length > 0) && (
                <div className="wf-detail-section">
                  <span className="wf-detail-label">Tools &amp; Integrations</span>
                  <div className="wf-detail-tags">
                    {selectedAgent.archetype && (
                      <span className="sf-mini-tag sf-tag-accent">{selectedAgent.archetype}</span>
                    )}
                    {selectedAgent.mcp_servers.map((mcp) => (
                      <button
                        key={mcp}
                        type="button"
                        className="sf-chip-btn"
                        title="Configure MCP server in Settings"
                        onClick={() => {
                          closeDetailDrawer();
                          navigationActions.openSurface("settings", { subTab: "mcp" });
                        }}
                      >
                        MCP: {mcp}
                      </button>
                    ))}
                    {selectedAgent.tools.map((tool) => (
                      <span key={tool} className="sf-mini-tag">
                        {tool}
                      </span>
                    ))}
                  </div>
                </div>
              )}

              {/* Budget Info (only shown when budgetsEnabled) */}
              {budgetsEnabled && (
                <div className="wf-detail-section">
                  <span className="wf-detail-label">Budget</span>
                  <div className="wf-budget-pill-row">
                    <span className="wf-budget-kv">
                      Profile:{" "}
                      <strong>{selectedAgent.default_budget?.profile || "standard"}</strong>
                    </span>
                    {selectedAgent.default_budget?.max_tokens && (
                      <span className="wf-budget-kv">
                        ·{" "}
                        <strong>
                          {formatCompactNumber(selectedAgent.default_budget.max_tokens)}
                        </strong>{" "}
                        tokens
                      </span>
                    )}
                    {selectedAgent.default_budget?.max_tool_calls && (
                      <span className="wf-budget-kv">
                        · <strong>{selectedAgent.default_budget.max_tool_calls}</strong> tool calls
                      </span>
                    )}
                  </div>
                </div>
              )}
            </div>

            <div className="wf-detail-foot">
              <button
                type="button"
                className="btn-primary wf-detail-primary-cta"
                onClick={() => {
                  const id = selectedAgent.id;
                  closeDetailDrawer();
                  void chatActions.newChat(id);
                }}
              >
                Chat with Specialist
              </button>
              <div className="wf-detail-secondary-actions">
                <button
                  type="button"
                  className="btn-secondary btn-xs"
                  onClick={() => {
                    const id = selectedAgent.id;
                    closeDetailDrawer();
                    void chatActions.triggerAgent(id, true);
                  }}
                >
                  Dry-Run (Observe)
                </button>
                <button
                  type="button"
                  className={`btn-secondary btn-xs ${editingConfig ? "active" : ""}`}
                  onClick={() => beginInlineConfigEdit(selectedAgent)}
                >
                  {editingConfig ? "Close Edit" : "Edit Config"}
                </button>
              </div>
              {latestRunThreadId && (
                <button
                  type="button"
                  className="btn-secondary btn-xs wf-detail-studio-cta"
                  title="Open this specialist's latest dry-run or execution thread"
                  onClick={() => {
                    const tid = latestRunThreadId;
                    closeDetailDrawer();
                    chatActions.selectThread(tid, true);
                  }}
                >
                  Open Latest Run ↗
                </button>
              )}
              <button
                type="button"
                className="btn-ghost btn-xs wf-detail-studio-cta"
                title="Edit full instructions in AGENT.md Studio"
                onClick={() => openStudioForAgent(selectedAgent.id)}
              >
                Open in AGENT.md Studio
              </button>
            </div>
          </aside>
        </div>
      )}

      {/* Starter Templates Picker inside + New Specialist */}
      {templatePickerOpen && (
        <div
          className="sf-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="New Specialist — Starter Templates"
          onClick={(e) => {
            if (e.target === e.currentTarget) setTemplatePickerOpen(false);
          }}
        >
          <div className="wf-picker-card">
            <div className="sf-modal-head">
              <div>
                <h3>New Specialist</h3>
                <p className="sf-modal-subtitle">
                  Choose a least-privilege starter template or build a custom specialist from
                  scratch.
                </p>
              </div>
              <button
                type="button"
                className="sf-modal-close"
                aria-label="Close"
                onClick={() => setTemplatePickerOpen(false)}
              >
                ×
              </button>
            </div>

            <div className="wf-picker-body">
              <div className="wf-template-grid">
                {templates.map((tpl) => (
                  <button
                    key={tpl.id}
                    type="button"
                    className="wf-template-card"
                    onClick={() => launchFromTemplate(tpl)}
                  >
                    <div className="wf-template-card-head">
                      <span className="wf-template-card-name">{tpl.label}</span>
                      <span className="wf-template-card-tier">
                        {formatTierLabel(tpl.default_autonomy_tier)}
                      </span>
                    </div>
                    <p className="wf-template-card-desc">{tpl.description}</p>
                    <div className="wf-template-card-meta">
                      {budgetsEnabled && tpl.default_budget.profile && (
                        <span className="sf-mini-tag">{tpl.default_budget.profile}</span>
                      )}
                      {tpl.recommended_tools.slice(0, 3).map((tool) => (
                        <span key={tool} className="sf-mini-tag">
                          {tool}
                        </span>
                      ))}
                    </div>
                  </button>
                ))}
              </div>
            </div>

            <div className="sf-modal-foot sf-modal-foot-split">
              <button
                type="button"
                className="btn-ghost"
                onClick={() => setTemplatePickerOpen(false)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn-secondary"
                onClick={() => {
                  const customTpl = templates.find((t) => t.id === "custom") ?? null;
                  launchFromTemplate(customTpl);
                }}
              >
                Start from Scratch →
              </button>
            </div>
          </div>
        </div>
      )}

      {drawerOpen && (
        <GuidedSpecialistDrawer
          open={drawerOpen}
          initialTemplate={drawerTemplate}
          onClose={() => setDrawerOpen(false)}
          onActivated={(agentId) => {
            navigationActions.openSurface("workforce", {
              subTab: "specialists",
              agentId: null,
            });
            setSelectedAgentId(agentId);
          }}
        />
      )}
    </div>
  );
};
