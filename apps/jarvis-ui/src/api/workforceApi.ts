import type {
  ActivateSpecialistRequest,
  AgentRawResponse,
  AgentSummary,
  AttachmentRecord,
  AutonomyTier,
  DraftSpecialistRequest,
  DraftSpecialistResponse,
  DryRunReport,
  DryRunSpecialistRequest,
  McpConfigResponse,
  McpIntegration,
  RunRecord,
  SpecialistTemplateRecord,
  UpsertMcpServerRequest,
} from "../types/jarvis";
import type { ApiTransport } from "./http";

/**
 * Fallback starter templates matching user-approved archetype defaults
 * (`researcher`/`sentinel` -> `observe`, `engineer`/`analyst`/`custom` -> `recommend`),
 * used automatically if an older daemon does not expose GET /api/workforce/templates yet.
 */
export const DEFAULT_SPECIALIST_TEMPLATES: SpecialistTemplateRecord[] = [
  {
    id: "engineer",
    label: "Engineer",
    description: "Builds features, fixes bugs, writes tests, and opens clean git diffs.",
    default_autonomy_tier: "recommend",
    default_budget: {
      profile: "standard",
      max_tokens: 500_000,
      max_tool_calls: 60,
      max_wall_clock_secs: 900,
      max_workers: 3,
      warn_threshold_pct: 80,
    },
    recommended_tools: ["view", "edit", "create", "grep", "glob"],
  },
  {
    id: "researcher",
    label: "Researcher",
    description: "Read-only synthesis across codebases, web docs, and the Knowledge Base.",
    default_autonomy_tier: "observe",
    default_budget: {
      profile: "deep",
      max_tokens: 1_500_000,
      max_tool_calls: 180,
      max_wall_clock_secs: 3_600,
      max_workers: 4,
      warn_threshold_pct: 80,
    },
    recommended_tools: ["view", "grep", "glob", "web_fetch"],
  },
  {
    id: "sentinel",
    label: "Sentinel",
    description: "Lightweight recurring monitor for alerts, SLAs, PRs, and folders.",
    default_autonomy_tier: "observe",
    default_budget: {
      profile: "quick",
      max_tokens: 150_000,
      max_tool_calls: 20,
      max_wall_clock_secs: 300,
      max_workers: 1,
      warn_threshold_pct: 80,
    },
    recommended_tools: ["view", "grep", "jarvis_emit_event"],
  },
  {
    id: "analyst",
    label: "Analyst",
    description: "Produces structured executive reports, tables, audits, and wiki briefs.",
    default_autonomy_tier: "recommend",
    default_budget: {
      profile: "standard",
      max_tokens: 500_000,
      max_tool_calls: 60,
      max_wall_clock_secs: 900,
      max_workers: 2,
      warn_threshold_pct: 80,
    },
    recommended_tools: ["view", "grep", "glob"],
  },
  {
    id: "custom",
    label: "Custom Specialist",
    description: "Start from a clean scoped AGENT.md contract tailored to your workflow.",
    default_autonomy_tier: "recommend",
    default_budget: {
      profile: "standard",
      max_tokens: 500_000,
      max_tool_calls: 60,
      max_wall_clock_secs: 900,
      max_workers: 2,
      warn_threshold_pct: 80,
    },
    recommended_tools: ["view", "grep"],
  },
];

export function createWorkforceApi(http: ApiTransport) {
  return {
    listAgents(): Promise<AgentSummary[]> {
      return http.request("/api/agents");
    },

    getAgentRaw(agentId: string): Promise<AgentRawResponse> {
      return http.request(`/api/agents/${encodeURIComponent(agentId)}/raw`);
    },

    generateAgent(description: string): Promise<AgentRawResponse> {
      return http.request("/api/agents/generate", {
        method: "POST",
        body: JSON.stringify({ description }),
      });
    },

    saveAgent(
      agentId: string,
      raw: string
    ): Promise<{ saved: boolean; id: string; agent: AgentSummary | null }> {
      return http.request(`/api/agents/${encodeURIComponent(agentId)}`, {
        method: "PUT",
        body: JSON.stringify({ raw }),
      });
    },

    deleteAgent(agentId: string): Promise<{ deleted: boolean; id: string }> {
      return http.request(`/api/agents/${encodeURIComponent(agentId)}`, {
        method: "DELETE",
      });
    },

    triggerAgent(
      agentId: string,
      prompt?: string,
      threadId?: string,
      dryRun = false,
      attachments?: AttachmentRecord[],
      freshThread?: boolean
    ): Promise<RunRecord> {
      return http.request(`/api/agents/${encodeURIComponent(agentId)}/trigger`, {
        method: "POST",
        body: JSON.stringify({
          prompt,
          thread_id: threadId,
          dry_run: dryRun,
          fresh_thread: freshThread,
          attachments,
        }),
      });
    },

    // Phase 4 Workforce Guided Lifecycle endpoints
    async listSpecialistTemplates(): Promise<SpecialistTemplateRecord[]> {
      const list = await http.requestOptional<SpecialistTemplateRecord[] | null>(
        "/api/workforce/templates",
        null
      );
      return list && list.length > 0 ? list : DEFAULT_SPECIALIST_TEMPLATES;
    },

    draftSpecialist(payload: DraftSpecialistRequest): Promise<DraftSpecialistResponse> {
      return http.request("/api/workforce/specialists/draft", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    dryRunSpecialist(
      specialistId: string,
      payload?: DryRunSpecialistRequest
    ): Promise<DryRunReport> {
      return http.request(
        `/api/workforce/specialists/${encodeURIComponent(specialistId)}/dry-run`,
        {
          method: "POST",
          body: JSON.stringify(payload ?? {}),
        }
      );
    },

    activateSpecialist(
      specialistId: string,
      payload?: ActivateSpecialistRequest
    ): Promise<{ activated?: boolean; agent?: AgentSummary | null }> {
      return http.request(
        `/api/workforce/specialists/${encodeURIComponent(specialistId)}/activate`,
        {
          method: "POST",
          body: JSON.stringify(payload ?? {}),
        }
      );
    },

    updateAgentAutonomy(
      agentId: string,
      autonomyTier: AutonomyTier
    ): Promise<AgentSummary> {
      return http.request(`/api/agents/${encodeURIComponent(agentId)}/autonomy`, {
        method: "PATCH",
        body: JSON.stringify({ autonomy_tier: autonomyTier }),
      });
    },

    // MCP Integrations
    listMcpIntegrations(): Promise<McpIntegration[]> {
      return http.request("/api/mcp");
    },

    getMcpConfig(): Promise<McpConfigResponse> {
      return http.request("/api/mcp/config");
    },

    saveMcpConfig(raw: string): Promise<{ path: string; servers: McpIntegration[] }> {
      return http.request("/api/mcp/config", {
        method: "PUT",
        body: JSON.stringify({ raw }),
      });
    },

    createMcpIntegration(payload: UpsertMcpServerRequest): Promise<McpIntegration> {
      return http.request("/api/mcp", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    updateMcpIntegration(
      id: string,
      payload: UpsertMcpServerRequest
    ): Promise<McpIntegration> {
      return http.request(`/api/mcp/${encodeURIComponent(id)}`, {
        method: "PUT",
        body: JSON.stringify(payload),
      });
    },

    toggleMcpIntegration(id: string, enabled: boolean): Promise<McpIntegration> {
      return http.request(`/api/mcp/${encodeURIComponent(id)}`, {
        method: "PATCH",
        body: JSON.stringify({ enabled }),
      });
    },

    deleteMcpIntegration(id: string): Promise<{ deleted: boolean; id: string }> {
      return http.request(`/api/mcp/${encodeURIComponent(id)}`, {
        method: "DELETE",
      });
    },

    checkMcpIntegration(id: string): Promise<McpIntegration> {
      return http.request(`/api/mcp/${encodeURIComponent(id)}/check`, {
        method: "POST",
      });
    },
  };
}
