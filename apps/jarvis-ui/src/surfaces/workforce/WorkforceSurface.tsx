import React, { useEffect, useMemo, useState } from "react";
import { AgentStudio } from "../../components/AgentStudio";
import { MemoryPanel } from "../../components/MemoryPanel";
import { emitToast } from "../../lib/toast";
import { formatCompactNumber } from "../../lib/usage";
import { chatActions } from "../../state/chatStore";
import { selectAvailableModels, useConnectionStore } from "../../state/connectionStore";
import { navigationActions, useNavigationStore } from "../../state/navigationStore";
import { selectBudgetsEnabled, useSettingsStore } from "../../state/settingsStore";
import { useWorkforceStore, workforceActions } from "../../state/workforceStore";
import type {
  AutonomyTier,
  SpecialistTemplateRecord,
  WorkforceSubTab,
} from "../../types/jarvis";
import { GuidedSpecialistDrawer } from "./GuidedSpecialistDrawer";

function formatTierLabel(tier?: AutonomyTier | null): string {
  if (!tier) return "recommend";
  return tier;
}

export const WorkforceSurface: React.FC = () => {
  const { workforceSubTab, studioSelectedAgentId, memoryInitialPath, memoryPathNonce } =
    useNavigationStore();
  const { agents, templates, integrations, memories, kbRevision } = useWorkforceStore();
  const providersStatus = useConnectionStore((s) => s.providersStatus);
  const budgetsEnabled = useSettingsStore(selectBudgetsEnabled);

  const [specialistMode, setSpecialistMode] = useState<"roster" | "studio">(
    studioSelectedAgentId ? "studio" : "roster"
  );
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [drawerTemplate, setDrawerTemplate] = useState<SpecialistTemplateRecord | null>(null);
  const [updatingTierId, setUpdatingTierId] = useState<string | null>(null);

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
    }
  }, [studioSelectedAgentId]);

  const setSubTab = (next: WorkforceSubTab) => {
    navigationActions.openSurface("workforce", { subTab: next });
  };

  const jarvisAgent = useMemo(() => agents.find((a) => a.id === "jarvis") ?? null, [agents]);
  const specialists = useMemo(
    () => agents.filter((a) => a.id !== "jarvis" && !a.archived),
    [agents]
  );

  const handleChangeTier = async (agentId: string, tier: AutonomyTier) => {
    setUpdatingTierId(agentId);
    try {
      await workforceActions.updateAgentAutonomy(agentId, tier);
      emitToast({
        kind: "ok",
        title: `Updated ${agentId} autonomy`,
        detail: `Set to ${tier}`,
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

  return (
    <div className="sf-surface">
      <div className="sf-subbar">
        <div className="sf-subtabs" role="tablist" aria-label="Workforce sections">
          {(
            [
              ["specialists", `Specialists (${specialists.length})`],
              ["templates", `Starter Templates (${templates.length})`],
              ["knowledge", "Knowledge & Playbooks"],
            ] as Array<[WorkforceSubTab, string]>
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={workforceSubTab === id}
              className={`sf-subtab ${workforceSubTab === id ? "active" : ""}`}
              onClick={() => setSubTab(id)}
            >
              {label}
            </button>
          ))}
        </div>

        <div className="sf-btn-group">
          {workforceSubTab === "specialists" && (
            <div className="segmented-mini" role="group" aria-label="Specialist view mode">
              <button
                type="button"
                className={`seg-btn ${specialistMode === "roster" ? "active" : ""}`}
                onClick={() => setSpecialistMode("roster")}
              >
                Roster
              </button>
              <button
                type="button"
                className={`seg-btn ${specialistMode === "studio" ? "active" : ""}`}
                onClick={() => setSpecialistMode("studio")}
              >
                AGENT.md Studio
              </button>
            </div>
          )}
          {workforceSubTab !== "knowledge" && (
            <button
              type="button"
              className="btn-primary btn-xs"
              onClick={() => {
                setDrawerTemplate(null);
                setDrawerOpen(true);
              }}
            >
              + New Specialist
            </button>
          )}
        </div>
      </div>

      <div className="sf-body">
        {workforceSubTab === "specialists" && specialistMode === "roster" && (
          <div className="sf-scroll-page">
            {jarvisAgent && (
              <div className="sf-jarvis-core-card">
                <div className="sf-jarvis-core-left">
                  <div className="sf-title-row">
                    <h3>Jarvis</h3>
                    <span className="sf-mini-tag sf-tag-accent">Primary Orchestrator</span>
                    <span className="sf-mini-tag sf-tag-live">Always Active</span>
                  </div>
                  <p className="sf-jarvis-core-desc">
                    {jarvisAgent.description ||
                      "Your single persistent AI chief-of-staff coordinating specialists, missions, and memory."}
                  </p>
                </div>
                <div className="sf-btn-group">
                  <button
                    type="button"
                    className="btn-primary btn-xs"
                    onClick={() => void chatActions.newChat("jarvis")}
                  >
                    Chat with Jarvis
                  </button>
                  <button
                    type="button"
                    className="btn-secondary btn-xs"
                    onClick={() => {
                      navigationActions.openSurface("workforce", {
                        subTab: "specialists",
                        agentId: "jarvis",
                      });
                      setSpecialistMode("studio");
                    }}
                  >
                    Edit Instructions
                  </button>
                </div>
              </div>
            )}

            <div className="sf-card-grid">
              {specialists.map((agent) => {
                const tier = formatTierLabel(agent.autonomy_tier);
                const budgetLabel = agent.default_budget?.profile
                  ? agent.default_budget.profile
                  : agent.default_budget?.max_tokens
                    ? `${formatCompactNumber(agent.default_budget.max_tokens)} tok`
                    : "standard";
                const descText = agent.description || "Tool-scoped specialist.";
                return (
                  <article key={agent.id} className="sf-specialist-card">
                    <div className="sf-specialist-head">
                      <div className="sf-specialist-identity">
                        <div className="sf-specialist-name-row">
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
                          <strong className="sf-specialist-name" title={agent.name}>
                            {agent.name}
                          </strong>
                        </div>
                        <span className="sf-specialist-handle" title={`@${agent.id}`}>
                          @{agent.id}
                        </span>
                      </div>
                      <div className="sf-btn-group">
                        {agent.draft && <span className="sf-mini-tag sf-tag-warn">draft</span>}
                        {typeof agent.active_mission_count === "number" &&
                          agent.active_mission_count > 0 && (
                            <span className="sf-mini-tag sf-tag-live">
                              {agent.active_mission_count} active
                            </span>
                          )}
                      </div>
                    </div>

                    <p className="sf-specialist-desc" title={descText}>
                      {descText}
                    </p>

                    <div className="sf-specialist-meta">
                      {agent.archetype && (
                        <span className="sf-mini-tag sf-tag-accent">{agent.archetype}</span>
                      )}
                      {budgetsEnabled && (
                        <span className="sf-mini-tag">budget: {budgetLabel}</span>
                      )}
                      {agent.mcp_servers.map((mcp) => (
                        <button
                          key={mcp}
                          type="button"
                          className="sf-chip-btn"
                          title="Configure MCP server in Settings"
                          onClick={() =>
                            navigationActions.openSurface("settings", { subTab: "mcp" })
                          }
                        >
                          MCP: {mcp}
                        </button>
                      ))}
                    </div>

                    <div className="sf-specialist-foot">
                      <select
                        className={`sf-tier-select sf-tier-${tier}`}
                        aria-label={`Autonomy tier for ${agent.name}`}
                        title="Autonomy tier (Observe / Recommend / Execute)"
                        disabled={updatingTierId === agent.id}
                        value={agent.autonomy_tier ?? "recommend"}
                        onChange={(e) =>
                          void handleChangeTier(agent.id, e.target.value as AutonomyTier)
                        }
                      >
                        <option value="observe">Observe</option>
                        <option value="recommend">Recommend</option>
                        <option value="execute">Execute</option>
                      </select>

                      <div className="sf-btn-group">
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          onClick={() => void chatActions.newChat(agent.id)}
                        >
                          Chat
                        </button>
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          onClick={() => void chatActions.triggerAgent(agent.id, true)}
                        >
                          Dry-Run
                        </button>
                        <button
                          type="button"
                          className="btn-secondary btn-xs"
                          onClick={() => {
                            navigationActions.openSurface("workforce", {
                              subTab: "specialists",
                              agentId: agent.id,
                            });
                            setSpecialistMode("studio");
                          }}
                        >
                          Edit
                        </button>
                      </div>
                    </div>
                  </article>
                );
              })}

              {specialists.length === 0 && (
                <div className="sf-empty-state">
                  No persistent specialists yet. Click <strong>+ New Specialist</strong> or start
                  from a Starter Template.
                </div>
              )}
            </div>
          </div>
        )}

        {workforceSubTab === "specialists" && specialistMode === "studio" && (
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

        {workforceSubTab === "templates" && (
          <div className="sf-scroll-page">
            <div className="sf-page-intro">
              <h3>Starter Archetype Templates</h3>
              <p className="muted">
                Least-privilege starting contracts for new specialists and ephemeral mission
                workers. <code>researcher</code> and <code>sentinel</code> default to{" "}
                <strong>Observe</strong>; <code>engineer</code>, <code>analyst</code>, and{" "}
                <code>custom</code> default to <strong>Recommend</strong>.
              </p>
            </div>
            <div className="sf-card-grid">
              {templates.map((tpl) => (
                <article key={tpl.id} className="sf-specialist-card">
                  <div className="sf-specialist-head">
                    <div className="sf-specialist-identity">
                      <strong className="sf-specialist-name" title={tpl.label}>
                        {tpl.label}
                      </strong>
                      <span className="sf-specialist-handle" style={{ paddingLeft: 0 }}>
                        archetype: {tpl.id}
                      </span>
                    </div>
                    <span className={`sf-mini-tag sf-tier-${tpl.default_autonomy_tier}`}>
                      {tpl.default_autonomy_tier}
                    </span>
                  </div>
                  <p className="sf-specialist-desc" title={tpl.description}>
                    {tpl.description}
                  </p>
                  <div className="sf-specialist-meta">
                    {budgetsEnabled && (
                      <>
                        <span className="sf-mini-tag">
                          budget: {tpl.default_budget.profile || "standard"}
                        </span>
                        {tpl.default_budget.max_tokens && (
                          <span className="sf-mini-tag">
                            {formatCompactNumber(tpl.default_budget.max_tokens)} tok
                          </span>
                        )}
                        {tpl.default_budget.max_tool_calls && (
                          <span className="sf-mini-tag">
                            {tpl.default_budget.max_tool_calls} tools
                          </span>
                        )}
                      </>
                    )}
                    {tpl.recommended_tools.slice(0, 3).map((tool) => (
                      <span key={tool} className="sf-mini-tag">
                        {tool}
                      </span>
                    ))}
                  </div>
                  <div className="sf-specialist-foot">
                    <span className="muted" style={{ fontSize: 11.5 }}>
                      Default tier: {tpl.default_autonomy_tier}
                    </span>
                    <button
                      type="button"
                      className="btn-primary btn-xs"
                      onClick={() => {
                        setDrawerTemplate(tpl);
                        setDrawerOpen(true);
                      }}
                    >
                      Draft from Template →
                    </button>
                  </div>
                </article>
              ))}
            </div>
          </div>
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

      {drawerOpen && (
        <GuidedSpecialistDrawer
          open={drawerOpen}
          initialTemplate={drawerTemplate}
          onClose={() => setDrawerOpen(false)}
          onActivated={(agentId) => {
            navigationActions.openSurface("workforce", {
              subTab: "specialists",
              agentId,
            });
          }}
        />
      )}
    </div>
  );
};
