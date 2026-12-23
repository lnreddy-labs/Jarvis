import { DEFAULT_SPECIALIST_TEMPLATES, jarvisClient } from "../api";
import {
  extractPreferredNameFromMemories,
  persistStoredPreferredName,
  PREFERRED_NAME_MEMORY_KEY,
  readStoredPreferredName,
  sanitizePreferredName,
} from "../lib/greetings";
import type {
  ActivateSpecialistRequest,
  AgentSummary,
  AutonomyTier,
  DraftSpecialistRequest,
  DraftSpecialistResponse,
  DryRunReport,
  DryRunSpecialistRequest,
  McpIntegration,
  MemoryRecord,
  SpecialistTemplateRecord,
} from "../types/jarvis";
import { createStore, useStore } from "./createStore";

export interface WorkforceState {
  agents: AgentSummary[];
  templates: SpecialistTemplateRecord[];
  integrations: McpIntegration[];
  memories: MemoryRecord[];
  kbRevision: number;
  preferredName: string | null;
}

export const workforceStore = createStore<WorkforceState>({
  agents: [],
  templates: DEFAULT_SPECIALIST_TEMPLATES,
  integrations: [],
  memories: [],
  kbRevision: 0,
  preferredName: readStoredPreferredName(),
});

export const workforceActions = {
  async refreshAgents() {
    try {
      const list = await jarvisClient.listAgents();
      workforceStore.setState({ agents: list });
    } catch {
      // ignore
    }
  },

  async refreshTemplates() {
    try {
      const list = await jarvisClient.listSpecialistTemplates();
      workforceStore.setState({ templates: list });
    } catch {
      // keep fallback defaults
    }
  },

  async refreshIntegrations() {
    try {
      const list = await jarvisClient.listMcpIntegrations();
      workforceStore.setState({ integrations: list });
    } catch {
      // ignore
    }
  },

  async refreshMemories() {
    try {
      const list = await jarvisClient.listMemory();
      const fromMem = extractPreferredNameFromMemories(list);
      if (fromMem) {
        persistStoredPreferredName(fromMem);
      }
      workforceStore.setState((prev) => ({
        ...prev,
        memories: list,
        preferredName: fromMem ?? prev.preferredName,
      }));
    } catch {
      // ignore
    }
  },

  async savePreferredName(rawName: string) {
    const cleaned = sanitizePreferredName(rawName);
    workforceStore.setState({ preferredName: cleaned });
    persistStoredPreferredName(cleaned);
    try {
      if (cleaned) {
        await jarvisClient.saveMemory("global", PREFERRED_NAME_MEMORY_KEY, cleaned);
      } else {
        const existing = workforceStore
          .getState()
          .memories.find((m) => m.key.trim().toLowerCase() === PREFERRED_NAME_MEMORY_KEY);
        if (existing) {
          await jarvisClient.deleteMemory(existing.id);
        }
      }
      await workforceActions.refreshMemories();
    } catch {
      // localStorage already updated cleanly
    }
  },

  async draftSpecialist(payload: DraftSpecialistRequest): Promise<DraftSpecialistResponse> {
    const res = await jarvisClient.draftSpecialist(payload);
    void workforceActions.refreshAgents();
    return res;
  },

  async dryRunSpecialist(
    specialistId: string,
    payload?: DryRunSpecialistRequest
  ): Promise<DryRunReport> {
    const report = await jarvisClient.dryRunSpecialist(specialistId, payload);
    void workforceActions.refreshAgents();
    return report;
  },

  async activateSpecialist(specialistId: string, payload?: ActivateSpecialistRequest) {
    const res = await jarvisClient.activateSpecialist(specialistId, payload);
    await workforceActions.refreshAgents();
    return res;
  },

  async updateAgentAutonomy(agentId: string, tier: AutonomyTier): Promise<AgentSummary> {
    const updated = await jarvisClient.updateAgentAutonomy(agentId, tier);
    workforceStore.setState((prev) => ({
      ...prev,
      agents: prev.agents.map((a) => (a.id === agentId ? { ...a, ...updated } : a)),
    }));
    return updated;
  },

  bumpKbRevision() {
    workforceStore.setState((prev) => ({ ...prev, kbRevision: prev.kbRevision + 1 }));
  },
};

export function useWorkforceStore<S = WorkforceState>(
  selector?: (state: WorkforceState) => S
): S {
  return useStore(workforceStore, selector);
}
